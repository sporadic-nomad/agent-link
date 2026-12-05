//! What the registry says about each built-in and host driver, and its field rules.

mod common;

use agent_link::agent::compatibility::{Evidence, EvidenceKind};
use agent_link::agent::{ProfileRegistry, RpcOverrides, SeparationEvidence, SignInCommand};
use agent_link_config::{
    Driver, DriverDescriptor, DriverError, DriverRegistry, FieldControl, FieldDescriptor,
    FieldProblem, FieldTarget, InstanceId, Platform, SelectOption, SignInSupport, TextFormat,
    Transport, TransportSupport,
};
use common::TestProfile;
use serde_json::{Value, json};

const BOTH: [Transport; 2] = [Transport::AppSession, Transport::Terminal];
const CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const CODEX_EFFORTS: &[&str] = &[
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];
const PI_EFFORTS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

fn builtin(id: &str) -> DriverDescriptor {
    DriverRegistry::builtin().get(id).unwrap().clone()
}

fn register(driver: Driver) -> Result<DriverDescriptor, DriverError> {
    let mut registry = DriverRegistry::builtin();
    registry.register(driver)?;
    Ok(registry.descriptors().last().unwrap().clone())
}

/// Registers a driver that supports everything, with these fields.
fn with_fields(fields: Vec<FieldDescriptor>) -> Result<DriverDescriptor, DriverError> {
    register_fields(TestProfile::full("robot"), fields)
}

fn register_fields(
    profile: TestProfile,
    fields: Vec<FieldDescriptor>,
) -> Result<DriverDescriptor, DriverError> {
    register(
        fields
            .into_iter()
            .fold(profile.driver(), Driver::with_field),
    )
}

#[track_caller]
fn assert_problem(
    result: Result<DriverDescriptor, DriverError>,
    position: usize,
    problem: FieldProblem,
) {
    let expected = DriverError::Field {
        driver: "robot".into(),
        position,
        problem,
    };
    assert_eq!(result.unwrap_err(), expected);
}

fn env(name: &str) -> FieldTarget {
    FieldTarget::environment(name)
}

fn arg(option: &str) -> FieldTarget {
    FieldTarget::argument(option)
}

fn text(key: &str, target: FieldTarget) -> FieldDescriptor {
    FieldDescriptor::text(key, "Label", target)
}

fn region() -> FieldDescriptor {
    FieldDescriptor::select(
        "region",
        "Region",
        env("ROBOT_REGION"),
        [
            SelectOption::new("near", "Near"),
            SelectOption::new("far", "Far"),
        ],
    )
}

// ---- Built-in drivers ----

#[test]
fn every_builtin_profile_has_one_driver_in_the_same_order() {
    let registry = DriverRegistry::builtin();
    let ids: Vec<_> = registry.descriptors().map(|d| d.id.clone()).collect();
    assert_eq!(
        ids,
        ["claude", "opencode", "pi", "codex", "cursor", "antigravity"]
    );
    assert_eq!(ids, ProfileRegistry::builtin().ids());
    assert!(registry.get("robot").is_none());
    assert!(registry.profile("robot").is_none());
}

#[test]
fn builtin_facts_come_from_the_profiles() {
    let registry = DriverRegistry::builtin();
    for driver in registry.descriptors() {
        let profile = ProfileRegistry::builtin().get(&driver.id).unwrap();
        assert_eq!(registry.profile(&driver.id).unwrap().id(), driver.id);
        assert_eq!(driver.display_name, profile.display_name());
        assert_eq!(driver.homepage.as_deref(), profile.homepage());
        assert_eq!(driver.launchers, profile.launchers());
        assert_eq!(driver.config_dir_env.as_deref(), profile.config_dir_env());
    }
}

#[test]
fn builtin_transports_offer_exactly_these_controls() {
    // Transport, model, efforts and extra arguments.
    type Row = (Transport, bool, &'static [&'static str], bool);
    use Transport::{AppSession, Terminal};
    let expected: &[(&str, &[Row])] = &[
        (
            "claude",
            &[
                (AppSession, true, CLAUDE_EFFORTS, true),
                (Terminal, true, CLAUDE_EFFORTS, true),
            ],
        ),
        // ACP model controls are off. The terminal's model option is only declared, for
        // 1.18.21, so nothing covers 2.x.
        (
            "opencode",
            &[(AppSession, false, &[], true), (Terminal, false, &[], true)],
        ),
        (
            "pi",
            &[
                (AppSession, true, PI_EFFORTS, true),
                (Terminal, true, PI_EFFORTS, true),
            ],
        ),
        (
            "codex",
            &[
                (AppSession, true, CODEX_EFFORTS, true),
                (Terminal, true, CODEX_EFFORTS, true),
            ],
        ),
        ("cursor", &[(Terminal, false, &[], true)]),
        (
            "antigravity",
            &[(AppSession, false, &[], true), (Terminal, false, &[], true)],
        ),
    ];
    for (id, rows) in expected {
        let driver = builtin(id);
        let found: Vec<_> = driver
            .transports
            .iter()
            .map(|(transport, support)| {
                let efforts: Vec<_> = support.efforts.iter().map(String::as_str).collect();
                (*transport, support.model, efforts, support.extra_args)
            })
            .collect();
        let rows: Vec<_> = rows
            .iter()
            .map(|(transport, model, efforts, args)| (*transport, *model, efforts.to_vec(), *args))
            .collect();
        assert_eq!(found, rows, "{id}");
    }
}

#[test]
fn mcp_is_offered_only_where_the_profile_maps_it() {
    let mut registry = DriverRegistry::builtin();
    registry
        .register(TestProfile::full("robot").driver())
        .unwrap();
    // A terminal never sends ACP's session requests.
    let acp = TestProfile {
        mcp: Some(agent_link::tools::McpBackend::Acp),
        ..TestProfile::full("acp")
    };
    registry.register(acp.driver()).unwrap();
    for driver in registry.descriptors() {
        assert!(!driver.transports.is_empty(), "{}", driver.id);
        for (transport, support) in &driver.transports {
            let expected = match driver.id.as_str() {
                "claude" | "codex" | "pi" => true,
                "opencode" | "acp" => *transport == Transport::AppSession,
                _ => false,
            };
            assert_eq!(support.mcp, expected, "{} {transport:?}", driver.id);
        }
    }
}

#[test]
fn only_cursor_is_untested_and_terminal_only() {
    for driver in DriverRegistry::builtin().descriptors() {
        let is_cursor = driver.id == "cursor";
        assert_eq!(driver.untested, is_cursor, "{}", driver.id);
        let app_session = driver.transport(Transport::AppSession);
        assert_eq!(app_session.is_none(), is_cursor, "{}", driver.id);
        assert!(driver.transport(Transport::Terminal).is_some());
    }
}

#[test]
fn builtin_sign_in_and_account_support() {
    for platform in [
        Platform::current(),
        Platform::new("macos", "aarch64"),
        Platform::new("linux", "x86_64"),
    ] {
        for driver in DriverRegistry::builtin_on(platform).descriptors() {
            let expected = match driver.id.as_str() {
                "pi" => SignInSupport::NeedsProvider,
                _ => SignInSupport::Command,
            };
            assert_eq!(driver.sign_in, expected, "{}", driver.id);
            // Only Claude and Codex have passed the separation test, on macOS arm64 only.
            let tested = matches!(driver.id.as_str(), "claude" | "codex")
                && platform == Platform::new("macos", "aarch64");
            assert_eq!(driver.accounts, tested, "{}", driver.id);
        }
    }
}

#[test]
fn only_claude_and_cursor_have_fields() {
    for driver in DriverRegistry::builtin().descriptors() {
        let keys: Vec<_> = driver.fields.iter().map(|f| f.key.as_str()).collect();
        match driver.id.as_str() {
            "claude" => assert_eq!(keys, ["auto_compact_window"]),
            "cursor" => assert_eq!(keys, ["api_key"]),
            other => assert!(keys.is_empty(), "{other}: {keys:?}"),
        }
    }
    // Antigravity's key is an ordinary variable.
    let antigravity = ProfileRegistry::builtin().get("antigravity").unwrap();
    assert!(antigravity.check_user_env("GEMINI_API_KEY").is_ok());
}

#[test]
fn claudes_auto_compact_window_has_exact_limits() {
    let driver = builtin("claude");
    let field = &driver.fields[0];
    assert_eq!(field.target, arg("--autocompact"));
    assert_eq!(field.reserved_env, ["CLAUDE_CODE_AUTO_COMPACT_WINDOW"]);
    assert!(matches!(
        field.control,
        FieldControl::Text {
            format: TextFormat::Integer {
                min: 100_000,
                max: 1_000_000
            },
            ..
        }
    ));
    assert!(!field.label.trim().is_empty() && field.description.is_some());
    assert!(!field.secret && !field.routing);
    assert!(field.default.is_none() && field.visible_when.is_none());
    assert!(field.transports.iter().copied().eq(BOTH));

    for good in ["100000", "100001", "300000", "999999", "1000000"] {
        assert!(field.accepts(&json!(good)), "{good}");
    }
    for bad in [
        json!("99999"),
        json!("1000001"),
        json!("0300000"),
        json!("+300000"),
        json!("-300000"),
        json!(" 300000"),
        json!("300000\n"),
        json!("300,000"),
        json!("300000.0"),
        json!("3e5"),
        json!("99999999999999999999999999"),
        json!("many"),
        json!(""),
        json!(300_000),
        json!(true),
        Value::Null,
    ] {
        assert!(!field.accepts(&bad), "{bad}");
    }
}

#[test]
fn cursors_api_key_is_a_terminal_secret() {
    let driver = builtin("cursor");
    let field = &driver.fields[0];
    assert_eq!(field.target, env("CURSOR_API_KEY"));
    assert_eq!(field.control, FieldControl::Password);
    assert!(!field.label.trim().is_empty());
    assert!(field.secret && !field.routing);
    assert!(field.default.is_none() && field.reserved_env.is_empty());
    assert!(field.transports.iter().copied().eq([Transport::Terminal]));
}

// ---- Host drivers ----

#[test]
fn a_profile_with_only_an_id_is_a_plain_terminal_driver() {
    let driver = register(TestProfile::new("robot").driver()).unwrap();
    assert_eq!(driver.id, "robot");
    assert_eq!(driver.display_name, "robot");
    assert_eq!(driver.homepage, None);
    // The program a launch starts when the profile lists none.
    assert_eq!(driver.launchers, ["robot"]);
    assert_eq!(driver.sign_in, SignInSupport::None);
    assert!(!driver.accounts && driver.fields.is_empty());
    assert!(driver.untested, "it has no evidence");
    assert_eq!(driver.transport(Transport::AppSession), None);
    let terminal = driver.transport(Transport::Terminal).unwrap();
    assert!(!terminal.model && terminal.efforts.is_empty() && terminal.extra_args);
}

#[test]
fn app_sessions_need_a_program_override_and_a_launch() {
    let overrides = RpcOverrides::default()
        .with_model(true)
        .with_extra_args(true);
    let cases = [
        // Without a program override, the other overrides don't help.
        (true, overrides, false),
        // It reports overrides, but it has no RPC launch.
        (false, overrides.with_launcher(true), false),
        (true, overrides.with_launcher(true), true),
    ];
    for (rpc, overrides, expected) in cases {
        let profile = TestProfile {
            rpc,
            overrides,
            ..TestProfile::full("robot")
        };
        let driver = register(profile.driver()).unwrap();
        let offered = driver.transport(Transport::AppSession).is_some();
        assert_eq!(offered, expected, "{rpc} {overrides:?}");
        assert!(driver.transport(Transport::Terminal).is_some());
    }
}

#[test]
fn each_app_session_control_needs_its_own_override() {
    for model in [false, true] {
        for extra_args in [false, true] {
            let profile = TestProfile {
                overrides: RpcOverrides::default()
                    .with_launcher(true)
                    .with_model(model)
                    .with_extra_args(extra_args),
                ..TestProfile::full("robot")
            };
            let driver = profile.driver().with_efforts(["brisk", "deep"]);
            let driver = register(driver).unwrap();
            let app = driver.transport(Transport::AppSession).unwrap();
            assert_eq!((app.model, app.extra_args), (model, extra_args));
            assert_eq!(app.efforts.is_empty(), !model);
            // The terminal doesn't depend on RPC overrides.
            let terminal = driver.transport(Transport::Terminal).unwrap();
            assert!(terminal.model && terminal.extra_args);
            assert_eq!(terminal.efforts, ["brisk", "deep"]);
        }
    }
}

#[test]
fn efforts_must_be_listed_by_the_host_and_accepted_by_the_profile() {
    let efforts = |driver: Driver| {
        let driver = register(driver).unwrap();
        BOTH.map(|transport| driver.transport(transport).unwrap().efforts.clone())
    };
    let driver = || TestProfile::full("robot").driver();
    assert_eq!(efforts(driver()), [[""; 0]; 2]);
    let listed = ["deep", "high", "brisk", "deep"];
    assert_eq!(
        efforts(driver().with_efforts(listed)),
        [["deep", "brisk"], ["deep", "brisk"]]
    );
}

#[test]
fn a_host_can_turn_off_an_untested_terminal_model() {
    let driver = TestProfile::full("robot")
        .driver()
        .with_efforts(["deep"])
        .without_terminal_model()
        .untested();
    let driver = register(driver).unwrap();
    assert!(driver.untested);
    let terminal = driver.transport(Transport::Terminal).unwrap();
    assert!(!terminal.model && terminal.efforts.is_empty() && terminal.extra_args);
    let app: &TransportSupport = driver.transport(Transport::AppSession).unwrap();
    assert!(app.model);
    assert_eq!(app.efforts, ["deep"]);
}

#[test]
fn a_driver_without_evidence_is_untested() {
    const RECORD: &[Evidence] = &[Evidence::new(
        "ready screen",
        EvidenceKind::SyntheticFixture,
        "tests/ready.txt",
    )];
    for (compatibility, marked, expected) in [
        (&[][..], false, true),
        (&[][..], true, true),
        (RECORD, false, false),
        // Evidence for one thing doesn't remove the host's own mark.
        (RECORD, true, true),
    ] {
        let profile = TestProfile {
            compatibility,
            ..TestProfile::full("robot")
        };
        let mut driver = profile.driver();
        if marked {
            driver = driver.untested();
        }
        assert_eq!(register(driver).unwrap().untested, expected);
    }
}

#[test]
fn efforts_come_from_the_profile_unless_the_host_lists_them() {
    let driver = || {
        let profile = TestProfile {
            // Launches refuse `turbo`, and the second `deep` is a repeat.
            listed_efforts: &["deep", "turbo", "brisk", "deep"],
            ..TestProfile::full("robot")
        };
        profile.driver()
    };
    for (driver, expected) in [
        (driver(), &["deep", "brisk"][..]),
        (driver().with_efforts(["brisk"]), &["brisk"]),
        (driver().with_efforts([""; 0]), &[]),
    ] {
        let driver = register(driver).unwrap();
        for transport in BOTH {
            let support = driver.transport(transport).unwrap();
            assert_eq!(support.efforts, expected, "{transport:?}");
        }
    }
}

#[test]
fn builtin_drivers_offer_every_effort_their_profile_lists() {
    for driver in DriverRegistry::builtin().descriptors() {
        let profile = ProfileRegistry::builtin().get(&driver.id).unwrap();
        for support in driver.transports.values().filter(|support| support.model) {
            assert_eq!(support.efforts, profile.efforts(), "{}", driver.id);
        }
    }
}

#[test]
fn a_host_can_choose_the_model_that_is_tried() {
    let driver = || {
        let profile = TestProfile {
            needs_provider: true,
            ..TestProfile::full("robot")
        };
        profile.driver().with_efforts(["deep"])
    };
    for (driver, works) in [
        (driver(), false),
        (driver().with_sample_model("provider/model"), true),
    ] {
        let driver = register(driver).unwrap();
        for transport in BOTH {
            let support = driver.transport(transport).unwrap();
            assert_eq!(support.model, works, "{transport:?}");
            assert_eq!(support.efforts.len(), usize::from(works), "{transport:?}");
        }
    }
}

#[test]
fn efforts_need_a_model_that_can_be_chosen_alone() {
    let profile = TestProfile {
        needs_effort: true,
        ..TestProfile::full("robot")
    };
    let driver = register(profile.driver().with_efforts(["deep"])).unwrap();
    for transport in BOTH {
        let support = driver.transport(transport).unwrap();
        assert!(
            !support.model && support.efforts.is_empty(),
            "{transport:?}"
        );
    }
}

#[test]
fn a_host_can_turn_off_terminals() {
    let driver = TestProfile::full("robot").driver().without_terminal();
    let driver = register(driver.with_field(text("key", arg("--key")))).unwrap();
    assert_eq!(driver.transport(Transport::Terminal), None);
    assert!(driver.transport(Transport::AppSession).is_some());
    let transports = driver.fields[0].transports.iter().copied();
    assert!(transports.eq([Transport::AppSession]));
}

#[test]
fn fields_need_a_transport_that_can_apply_them() {
    let no_transports = || TestProfile::new("robot").driver().without_terminal();
    assert!(register(no_transports()).unwrap().transports.is_empty());
    for target in [arg("--key"), env("ROBOT_KEY")] {
        let result = register(no_transports().with_field(text("key", target)));
        assert_problem(result, 1, FieldProblem::NoTransport);
    }
    // App sessions without extra arguments can still set a variable.
    let app_only = || {
        let profile = TestProfile {
            overrides: RpcOverrides::default().with_launcher(true),
            ..TestProfile::full("robot")
        };
        let driver = profile.driver().without_terminal();
        driver.with_field(text("name", env("ROBOT_NAME")))
    };
    assert!(register(app_only()).is_ok());
    let result = register(app_only().with_field(text("key", arg("--key"))));
    assert_problem(result, 2, FieldProblem::NoTransport);
}

#[test]
fn host_sign_in_support_comes_from_the_profile() {
    for (command, expected) in [
        (SignInCommand::Fixed(&["login"]), SignInSupport::Command),
        (
            SignInCommand::WithProvider(&["login"]),
            SignInSupport::NeedsProvider,
        ),
    ] {
        let profile = TestProfile {
            sign_in: Some(command),
            ..TestProfile::new("robot")
        };
        assert_eq!(register(profile.driver()).unwrap().sign_in, expected);
    }
}

#[test]
fn accounts_need_a_config_folder_and_a_pass_on_this_platform() {
    const PASS: &[SeparationEvidence] = &[SeparationEvidence::passed(
        "1.0.0",
        "macos",
        "aarch64",
        "2026-01-01",
    )];
    const PROBLEM: &[SeparationEvidence] = &[SeparationEvidence::known_problem("1.0.0", None)];
    let cases = [
        (Some("ROBOT_HOME"), PASS, "macos", "aarch64", true),
        (Some("ROBOT_HOME"), PASS, "macos", "x86_64", false),
        (Some("ROBOT_HOME"), PASS, "linux", "aarch64", false),
        (Some("ROBOT_HOME"), PROBLEM, "macos", "aarch64", false),
        (Some("ROBOT_HOME"), &[], "macos", "aarch64", false),
        (None, PASS, "macos", "aarch64", false),
    ];
    for (config_dir, evidence, os, arch, expected) in cases {
        let mut registry = DriverRegistry::builtin_on(Platform::new(os, arch));
        let profile = TestProfile {
            config_dir,
            evidence,
            ..TestProfile::new("robot")
        };
        registry.register(profile.driver()).unwrap();
        let accounts = registry.get("robot").unwrap().accounts;
        assert_eq!(
            accounts, expected,
            "{config_dir:?} {evidence:?} {os} {arch}"
        );
    }
}

#[test]
fn a_wrapped_builtin_keeps_its_fields_and_place() {
    // Linux, where the built-in Claude has no evidence of its own.
    const PASS: &[SeparationEvidence] = &[SeparationEvidence::passed(
        "1.0.0",
        "linux",
        "x86_64",
        "2026-01-01",
    )];
    let platform = Platform::new("linux", "x86_64");
    let mut seen = Vec::new();
    let registry = DriverRegistry::builtin_wrapped(platform, |profile| {
        seen.push(profile.id().to_owned());
        if profile.id() != "claude" {
            return profile;
        }
        // A stand-in that has evidence and a config folder, but nothing else of Claude's.
        std::sync::Arc::new(TestProfile {
            config_dir: Some("CLAUDE_CONFIG_DIR"),
            evidence: PASS,
            ..TestProfile::new("claude")
        })
    });
    let plain = DriverRegistry::builtin_on(platform);
    let ids = |r: &DriverRegistry| r.descriptors().map(|d| d.id.clone()).collect::<Vec<_>>();
    assert_eq!(
        seen,
        ids(&plain),
        "every built-in passes through once, in order"
    );
    assert_eq!(ids(&registry), ids(&plain));

    let claude = registry.get("claude").unwrap();
    assert!(claude.accounts, "the wrapped profile's evidence counts");
    assert!(!plain.get("claude").unwrap().accounts);
    // The built-in's fields. Parts of them depend on the profile, so compare their keys.
    let keys = |d: &DriverDescriptor| d.fields.iter().map(|f| f.key.clone()).collect::<Vec<_>>();
    assert_eq!(keys(claude), keys(plain.get("claude").unwrap()));
    assert!(!claude.fields.is_empty());
    for driver in plain.descriptors().filter(|d| d.id != "claude") {
        assert_eq!(registry.get(&driver.id), Some(driver), "{}", driver.id);
    }
}

#[test]
#[should_panic(expected = "changed its ID")]
fn a_wrapped_builtin_cannot_change_its_id() {
    DriverRegistry::builtin_wrapped(Platform::current(), |profile| {
        if profile.id() == "codex" {
            std::sync::Arc::new(TestProfile::new("robot"))
        } else {
            profile
        }
    });
}

#[test]
fn driver_ids_leave_room_for_the_account_suffix() {
    let longest = "a".repeat(47);
    let too_long = "a".repeat(48);
    let account = |id: &str| InstanceId::new(format!("{id}_0123456789abcdef"));
    assert!(account(&longest).is_ok());
    assert!(account(&too_long).is_err());

    for good in [longest.as_str(), "a", "my-agent_2"] {
        let driver = register(TestProfile::new(good).driver()).unwrap();
        assert_eq!(driver.id, good);
    }
    for bad in [
        too_long.as_str(),
        "",
        "Robot",
        "2robot",
        "_robot",
        "-robot",
        "my robot",
        "robot.one",
        "robot\n",
        "röbot",
    ] {
        let error = register(TestProfile::new(bad).driver()).unwrap_err();
        assert_eq!(error, DriverError::InvalidId, "{bad:?}");
    }
}

#[test]
fn a_driver_id_cannot_look_like_an_extra_accounts() {
    // Otherwise, an account could take the place of the driver's built-in instance.
    for bad in [
        "pi_0123456789abcdef",
        "robot_ffffffffffffffff",
        "a_b_0123456789abcdef",
        "a_0123456789abcdef",
    ] {
        let error = register(TestProfile::new(bad).driver()).unwrap_err();
        assert_eq!(error, DriverError::InvalidId, "{bad}");
    }
    for good in [
        "robot_0123456789abcde",
        "robot_0123456789abcdef0",
        "robot_0123456789abcdeg",
        "robot-0123456789abcdef",
        "robot0123456789abcdef",
        "a0123456789abcdef",
        "robot_0123456789abcdef_",
    ] {
        let driver = register(TestProfile::new(good).driver()).unwrap();
        assert_eq!(driver.id, good);
    }
}

#[test]
fn a_driver_id_can_be_registered_only_once() {
    let mut registry = DriverRegistry::builtin();
    let again = registry.register(TestProfile::full("claude").driver());
    assert_eq!(again.unwrap_err(), DriverError::Duplicate("claude".into()));
    registry
        .register(TestProfile::new("robot").driver())
        .unwrap();
    let again = registry.register(TestProfile::full("robot").driver());
    assert_eq!(again.unwrap_err(), DriverError::Duplicate("robot".into()));
    // The first ones stay.
    assert_eq!(registry.get("claude").unwrap().display_name, "Claude");
    let robot = registry.get("robot").unwrap();
    assert!(robot.transport(Transport::AppSession).is_none());
    assert_eq!(registry.descriptors().count(), 7);
}

// ---- Fields ----

#[test]
fn a_new_set_of_fields_is_described_completely() {
    let driver = with_fields(vec![
        region()
            .with_default("near")
            .with_description("Where it runs"),
        FieldDescriptor::switch("beta", "Beta features", arg("--beta")).with_default(false),
        text("endpoint", env("ROBOT_ENDPOINT"))
            .routing()
            .with_placeholder("https://robot.test")
            .visible_when("region", ["far"]),
        FieldDescriptor::password("token", "Token", env("ROBOT_TOKEN")),
        FieldDescriptor::integer("limit", "Limit", arg("--limit"), 1, 9)
            .visible_when("beta", [true])
            .reserving_env(["ROBOT_LIMIT"]),
    ])
    .unwrap();
    // A UI needs nothing else, so it never has to know which driver this is.
    let both = json!(["app_session", "terminal"]);
    assert_eq!(
        serde_json::to_value(&driver.fields).unwrap(),
        json!([
            {
                "key": "region", "label": "Region", "description": "Where it runs",
                "control": {"type": "select", "options": [
                    {"value": "near", "label": "Near"}, {"value": "far", "label": "Far"},
                ]},
                "target": {"type": "environment", "name": "ROBOT_REGION"},
                "default": "near", "visible_when": null, "secret": false, "routing": false,
                "reserved_env": [], "transports": both,
            },
            {
                "key": "beta", "label": "Beta features", "description": null,
                "control": {"type": "switch"},
                "target": {"type": "argument", "option": "--beta"},
                "default": false, "visible_when": null, "secret": false, "routing": false,
                "reserved_env": [], "transports": both,
            },
            {
                "key": "endpoint", "label": "Label", "description": null,
                "control": {
                    "type": "text", "format": {"type": "any"},
                    "placeholder": "https://robot.test",
                },
                "target": {"type": "environment", "name": "ROBOT_ENDPOINT"},
                "default": null, "visible_when": {"field": "region", "values": ["far"]},
                "secret": false, "routing": true, "reserved_env": [], "transports": both,
            },
            {
                "key": "token", "label": "Token", "description": null,
                "control": {"type": "password"},
                "target": {"type": "environment", "name": "ROBOT_TOKEN"},
                "default": null, "visible_when": null, "secret": true, "routing": false,
                "reserved_env": [], "transports": both,
            },
            {
                "key": "limit", "label": "Limit", "description": null,
                "control": {
                    "type": "text", "format": {"type": "integer", "min": 1, "max": 9},
                    "placeholder": null,
                },
                "target": {"type": "argument", "option": "--limit"},
                "default": null, "visible_when": {"field": "beta", "values": [true]},
                "secret": false, "routing": false, "reserved_env": ["ROBOT_LIMIT"],
                "transports": both,
            },
        ])
    );
}

#[test]
fn saved_values_must_fit_the_control() {
    let switch = FieldDescriptor::switch("s", "S", arg("--s"));
    let password = FieldDescriptor::password("p", "P", env("P_TOKEN"));
    let text = text("t", env("T_TEXT"));
    let cases = [
        (
            &switch,
            vec![json!(true), json!(false)],
            vec![json!("true"), json!(1), json!(null)],
        ),
        (
            &region(),
            vec![json!("near"), json!("far")],
            vec![json!("Near"), json!(""), json!(true)],
        ),
        // Blank means that nothing is saved, so it isn't a value.
        (
            &password,
            vec![json!("k")],
            vec![json!(""), json!("a\0b"), json!(5), json!(null)],
        ),
        (
            &text,
            vec![json!("k"), json!("a b")],
            vec![json!(""), json!("a\0b"), json!(5), json!({})],
        ),
    ];
    for (field, good, bad) in cases {
        good.iter()
            .for_each(|v| assert!(field.accepts(v), "{} {v}", field.key));
        bad.iter()
            .for_each(|v| assert!(!field.accepts(v), "{} {v}", field.key));
    }
}

#[test]
fn fields_need_a_valid_key_and_a_label() {
    for key in ["", "Key", "1key", "my key", &"k".repeat(65)] {
        let fields = vec![region(), text(key, env("ROBOT_A"))];
        assert_problem(with_fields(fields), 2, FieldProblem::InvalidKey);
    }
    assert!(with_fields(vec![text(&"k".repeat(64), env("ROBOT_A"))]).is_ok());
    for label in ["", " \t"] {
        let field = FieldDescriptor::text("key", label, env("ROBOT_A"));
        assert_problem(with_fields(vec![field]), 1, FieldProblem::BlankLabel);
    }
}

#[test]
fn duplicate_fields_and_targets_are_refused() {
    let first = || text("one", env("ROBOT_A")).reserving_env(["ROBOT_B"]);
    let pair = |second| with_fields(vec![first(), second]);
    assert_problem(
        pair(text("one", env("ROBOT_C"))),
        2,
        FieldProblem::DuplicateKey,
    );
    // Windows ignores case in variable names, so this is the same on every platform.
    for name in ["ROBOT_A", "robot_a", "ROBOT_B", "Robot_B"] {
        assert_problem(
            pair(text("two", env(name))),
            2,
            FieldProblem::DuplicateTarget,
        );
        let reserves = text("two", env("ROBOT_C")).reserving_env([name]);
        assert_problem(pair(reserves), 2, FieldProblem::DuplicateTarget);
    }
    let twice = text("one", env("ROBOT_A")).reserving_env(["ROBOT_A"]);
    assert_problem(with_fields(vec![twice]), 1, FieldProblem::DuplicateTarget);

    let options = |a, b| with_fields(vec![text("one", arg(a)), text("two", arg(b))]);
    assert_problem(options("--a", "--a"), 2, FieldProblem::DuplicateTarget);
    // Options are case-sensitive.
    assert!(options("--a", "--A").is_ok());
    // Another driver can use the same keys and targets.
    let mut registry = DriverRegistry::builtin();
    for id in ["robot", "robot2"] {
        let driver = TestProfile::full(id).driver().with_field(first());
        registry.register(driver).unwrap();
    }
}

#[test]
fn targets_must_be_usable_names() {
    for option in [
        "", "-", "--", "word", "--a=b", "--a b", "--a\n", "--é", "-1", "---",
    ] {
        let result = with_fields(vec![text("key", arg(option))]);
        assert_problem(result, 1, FieldProblem::InvalidTarget);
    }
    assert!(with_fields(vec![text("key", arg("-a"))]).is_ok());
    // The last one is a name that shells can't keep.
    for name in ["", "1A", "A-B", "A B", "A=B", "UID"] {
        let result = with_fields(vec![text("key", env(name))]);
        assert_problem(result, 1, FieldProblem::InvalidTarget);
    }
    for name in ["", "A-B"] {
        let field = text("key", env("ROBOT_A")).reserving_env([name]);
        assert_problem(with_fields(vec![field]), 1, FieldProblem::InvalidTarget);
    }
}

#[test]
fn fields_cannot_set_what_the_app_manages() {
    let profile = || TestProfile {
        config_dir: Some("ROBOT_HOME"),
        login_storage: &["ROBOT_LOGINS"],
        refused: &["ROBOT_ACCESS", "--access", "bad", "7"],
        ..TestProfile::full("robot")
    };
    for name in [
        "PATH",
        "Path",
        "ROBOT_HOME",
        "ROBOT_LOGINS",
        "robot_logins",
        "ROBOT_ACCESS",
    ] {
        let result = register_fields(profile(), vec![text("key", env(name))]);
        assert_problem(result, 1, FieldProblem::ManagedTarget);
    }
    let result = register_fields(profile(), vec![text("key", arg("--access"))]);
    assert_problem(result, 1, FieldProblem::ManagedTarget);
    let switch = FieldDescriptor::switch("key", "Label", arg("--access"));
    assert_problem(
        register_fields(profile(), vec![switch]),
        1,
        FieldProblem::ManagedTarget,
    );
    // A number is checked with its lowest value.
    let number = FieldDescriptor::integer("key", "Label", arg("--number"), 7, 9);
    assert_problem(
        register_fields(profile(), vec![number]),
        1,
        FieldProblem::ManagedTarget,
    );
    // Every choice is checked, not only the first.
    let options = ["good", "bad"].map(|value| SelectOption::new(value, value));
    let field = FieldDescriptor::select("key", "Label", arg("--mode"), options);
    let result = register_fields(profile(), vec![field]);
    assert_problem(result, 1, FieldProblem::ManagedTarget);
}

#[test]
fn routing_and_key_variables_set_the_matching_flags() {
    let profile = || TestProfile {
        keys: &["ROBOT_KEY"],
        routing: &["ROBOT_URL"],
        ..TestProfile::full("robot")
    };
    // A missing flag would leave the variable out of a conversation's binding.
    for name in ["ROBOT_URL", "robot_url"] {
        let driver = register_fields(profile(), vec![text("key", env(name))]).unwrap();
        assert!(driver.fields[0].routing, "{name}");
    }
    // A credential must never be saved as plain text.
    for name in ["ROBOT_KEY", "robot_key"] {
        let result = register_fields(profile(), vec![text("key", env(name))]);
        assert_problem(result, 1, FieldProblem::InvalidSecret);
        let secret = text("key", env(name)).secret();
        assert!(register_fields(profile(), vec![secret]).is_ok());
    }
}

#[test]
fn secrets_stay_out_of_arguments_choices_and_defaults() {
    let problem = FieldProblem::InvalidSecret;
    let mut plain_password = FieldDescriptor::password("key", "Label", env("ROBOT_A"));
    plain_password.secret = false;
    for field in [
        plain_password,
        FieldDescriptor::password("key", "Label", arg("--token")),
        text("key", arg("--token")).secret(),
        region().secret(),
        FieldDescriptor::switch("key", "Label", env("ROBOT_A")).secret(),
        text("key", env("ROBOT_A")).secret().with_default("value"),
    ] {
        assert_problem(with_fields(vec![field]), 1, problem);
    }
}

#[test]
fn controls_and_defaults_must_make_sense() {
    let select = |options: &[(&str, &str)]| {
        let options = options.iter().map(|(v, l)| SelectOption::new(*v, *l));
        FieldDescriptor::select("key", "Label", env("ROBOT_A"), options)
    };
    for field in [
        select(&[]),
        select(&[("", "Blank")]),
        select(&[("a\0", "NUL")]),
        select(&[("a", " ")]),
        select(&[("a", "A"), ("a", "B")]),
        FieldDescriptor::integer("key", "Label", env("ROBOT_A"), 2, 1),
    ] {
        assert_problem(with_fields(vec![field]), 1, FieldProblem::InvalidControl);
    }
    let integer = || FieldDescriptor::integer("key", "Label", env("ROBOT_A"), 1, 5);
    let switch = || FieldDescriptor::switch("key", "Label", env("ROBOT_A"));
    for field in [
        region().with_default("middle"),
        region().with_default(true),
        integer().with_default("6"),
        text("key", env("ROBOT_A")).with_default(""),
        switch().with_default("false"),
        // Nothing is added while a switch is blank, so it can't be on by default.
        switch().with_default(true),
    ] {
        assert_problem(with_fields(vec![field]), 1, FieldProblem::InvalidDefault);
    }
    assert!(with_fields(vec![integer().with_default("5")]).is_ok());
}

#[test]
fn visibility_rules_must_be_able_to_match() {
    let switch = || FieldDescriptor::switch("beta", "Beta", arg("--beta"));
    let shown = |field: &str, values: Vec<Value>| {
        let rule = text("key", env("ROBOT_A")).visible_when(field, values);
        with_fields(vec![region(), switch(), text("free", env("ROBOT_B")), rule])
    };
    assert!(shown("region", vec![json!("near"), json!("far")]).is_ok());
    assert!(shown("beta", vec![json!(false)]).is_ok());
    for (field, values) in [
        ("missing", vec![json!("near")]),
        ("key", vec![json!("near")]),
        // Only a select or switch has known values.
        ("free", vec![json!("near")]),
        ("region", vec![]),
        ("region", vec![json!("middle")]),
        ("region", vec![json!("near"), json!("middle")]),
        ("region", vec![json!("near"), json!("near")]),
        ("region", vec![json!(true)]),
        ("beta", vec![json!("true")]),
    ] {
        assert_problem(shown(field, values), 4, FieldProblem::InvalidVisibility);
    }
}

#[test]
fn visibility_loops_are_refused_but_chains_are_not() {
    let switch = |key: &str, shown_by: &str| {
        let target = env(&format!("ROBOT_{}", key.to_uppercase()));
        let field = FieldDescriptor::switch(key, "Label", target);
        if shown_by.is_empty() {
            field
        } else {
            field.visible_when(shown_by, [true])
        }
    };
    let chain = vec![switch("a", "b"), switch("b", "c"), switch("c", "")];
    assert!(with_fields(chain).is_ok());
    let pair = vec![switch("a", "b"), switch("b", "a")];
    assert_problem(with_fields(pair), 1, FieldProblem::InvalidVisibility);
    // The first field leads into a loop that it isn't part of.
    let tail = vec![switch("a", "b"), switch("b", "c"), switch("c", "b")];
    assert_problem(with_fields(tail), 1, FieldProblem::InvalidVisibility);
}

#[test]
fn argument_fields_apply_only_where_extra_arguments_do() {
    let profile = || TestProfile {
        overrides: RpcOverrides::default().with_launcher(true),
        ..TestProfile::full("robot")
    };
    let fields = vec![text("a", arg("--a")), text("b", env("ROBOT_B"))];
    let driver = register_fields(profile(), fields).unwrap();
    let transports = |at: usize| driver.fields[at].transports.iter().copied();
    assert!(transports(0).eq([Transport::Terminal]));
    assert!(transports(1).eq(BOTH));
}

#[test]
fn a_failed_registration_changes_nothing() {
    let mut registry = DriverRegistry::builtin();
    let bad = TestProfile::full("robot").driver();
    let bad = bad.with_field(text("Bad", env("ROBOT_A")));
    assert!(registry.register(bad).is_err());
    assert!(registry.get("robot").is_none() && registry.profile("robot").is_none());
    registry
        .register(TestProfile::full("robot").driver())
        .unwrap();
}

#[test]
fn reserved_variables_follow_the_secret_and_routing_rules() {
    let profile = || TestProfile {
        keys: &["ROBOT_KEY"],
        routing: &["ROBOT_URL"],
        ..TestProfile::full("robot")
    };
    // The field changes the same setting as the variables it reserves, so a plain value
    // could be a key.
    for name in ["ROBOT_KEY", "robot_key"] {
        for target in [arg("--token"), env("ROBOT_TOKEN")] {
            let field = text("token", target).reserving_env([name]);
            let result = register_fields(profile(), vec![field]);
            assert_problem(result, 1, FieldProblem::InvalidSecret);
        }
        let field = text("token", env("ROBOT_TOKEN")).reserving_env([name]);
        assert!(register_fields(profile(), vec![field.secret()]).is_ok());
    }
    for name in ["ROBOT_URL", "robot_url"] {
        for target in [arg("--endpoint"), env("ROBOT_ENDPOINT")] {
            let field = text("endpoint", target).reserving_env(["ROBOT_OTHER", name]);
            let driver = register_fields(profile(), vec![field]).unwrap();
            assert!(driver.fields[0].routing, "{name}");
        }
    }
}

#[test]
fn fields_cannot_move_home_or_be_replaced_by_the_launch() {
    let profile = || TestProfile {
        rpc_env: &["ROBOT_RPC"],
        terminal_env: &["ROBOT_TERMINAL"],
        terminal_env_defaults: &["ROBOT_DEFAULT"],
        ..TestProfile::full("robot")
    };
    for name in [
        "HOME",
        "Home",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "ROBOT_RPC",
        "ROBOT_TERMINAL",
        "robot_terminal",
    ] {
        let result = register_fields(profile(), vec![text("key", env(name))]);
        assert_problem(result, 1, FieldProblem::ManagedTarget);
    }
    // A configured value wins over a default.
    assert!(register_fields(profile(), vec![text("key", env("ROBOT_DEFAULT"))]).is_ok());
}

#[test]
fn a_blank_switch_counts_as_off() {
    let driver = with_fields(vec![
        FieldDescriptor::switch("beta", "Beta", arg("--beta")),
        text("old", env("ROBOT_OLD")).visible_when("beta", [false]),
    ])
    .unwrap();
    let fields = serde_json::to_value(&driver.fields).unwrap();
    assert_eq!(fields[0]["default"], json!(false));
    // Other controls don't get one.
    assert_eq!(fields[1]["default"], Value::Null);
}

#[test]
fn errors_never_repeat_what_the_host_supplied() {
    let private = "private-text";
    let field = |target| FieldDescriptor::text("key", "Label", target);
    let secret_key = FieldDescriptor::text("Private-Text", "Label", env("ROBOT_A"));
    // Each field has one thing wrong with it, so each error is a different one.
    for (field, problem) in [
        (secret_key, FieldProblem::InvalidKey),
        (
            field(env("ROBOT_A")).with_default(format!("{private}\0")),
            FieldProblem::InvalidDefault,
        ),
        (field(arg(private)), FieldProblem::InvalidTarget),
        (field(env(private)), FieldProblem::InvalidTarget),
        (
            field(env("ROBOT_A")).visible_when(private, [private]),
            FieldProblem::InvalidVisibility,
        ),
    ] {
        let error = with_fields(vec![field]).unwrap_err();
        let shown = format!("{error} {error:?}").to_lowercase();
        assert!(!shown.contains(private), "{shown}");
        assert_problem(Err(error), 1, problem);
    }
    let error = register(TestProfile::new("Private-Text").driver()).unwrap_err();
    assert_eq!(error, DriverError::InvalidId);
    assert!(
        !format!("{error} {error:?}")
            .to_lowercase()
            .contains(private)
    );
    let shown = format!("{:?}", DriverRegistry::builtin());
    assert!(shown.contains("claude"), "{shown}");
}
