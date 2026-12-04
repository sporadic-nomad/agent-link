//! Resolution uses only the selected account's settings and already known facts.
mod common;

use Transport::{AppSession, Terminal};
use agent_link::agent::SeparationEvidence;
use agent_link_config::*;
use common::{TestProfile, repository::MemoryRepository};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

const EVIDENCE: &[SeparationEvidence] = &[SeparationEvidence::passed(
    "2.0",
    "fixture",
    "cpu",
    "2026-01-01",
)];
const ACCOUNT: &str = "robot_0123456789abcdef";
const OTHER: &str = "robot_fedcba9876543210";
const PRIVATE: &str = "private-marker";

fn id(s: &str) -> InstanceId {
    InstanceId::new(s).unwrap()
}
fn role() -> RoleId {
    RoleId::new("author").unwrap()
}
fn direct(s: &str) -> LaunchTarget {
    LaunchTarget::Instance(id(s))
}
fn secret(s: &str) -> StoredValue {
    StoredValue::Secret {
        reference: SecretRef {
            id: SecretId::new(s).unwrap(),
            backend: SecretBackendKind::OsKeychain,
            store: None,
        },
    }
}

struct Fixture {
    host: Host,
    settings: AgentSettings,
    status: BTreeMap<InstanceId, LaunchStatus>,
}
impl Fixture {
    fn new() -> Self {
        Self::with_builtins(DriverRegistry::builtin_on(Platform::new("fixture", "cpu")))
    }

    fn with_builtins(mut registry: DriverRegistry) -> Self {
        let robot = TestProfile {
            config_dir: Some("ROBOT_HOME"),
            keys: &["API_KEY"],
            routing: &["ENDPOINT"],
            login_storage: &["LOGIN"],
            refused: &["--owned"],
            incompatible_args: Some(("--detail", "--alternate")),
            private_arg_error: Some("--opaque="),
            private_rpc_error: Some("--terminal-only="),
            evidence: EVIDENCE,
            listed_efforts: &["deep", "brisk"],
            ..TestProfile::full("robot")
        };
        registry
            .register(
                robot
                    .driver()
                    .with_field(
                        FieldDescriptor::password(
                            "identity",
                            "Identity",
                            FieldTarget::environment("IDENTITY"),
                        )
                        .routing(),
                    )
                    .with_field(FieldDescriptor::text(
                        "detail",
                        "Detail",
                        FieldTarget::argument("--detail"),
                    ))
                    .with_field(FieldDescriptor::text(
                        "number",
                        "Number",
                        FieldTarget::argument("-n"),
                    ))
                    .with_field(
                        FieldDescriptor::switch(
                            "flag",
                            "Flag",
                            FieldTarget::argument("--flag-route"),
                        )
                        .routing(),
                    )
                    .with_field(
                        FieldDescriptor::switch(
                            "env_flag",
                            "Env flag",
                            FieldTarget::environment("ROUTE_FLAG"),
                        )
                        .routing(),
                    ),
            )
            .unwrap();
        // The RPC transport has neither model nor extra-argument overrides.
        registry
            .register(
                TestProfile {
                    overrides: agent_link::agent::RpcOverrides::default().with_launcher(true),
                    listed_efforts: &["deep"],
                    ..TestProfile::full("asymmetric")
                }
                .driver()
                .with_field(FieldDescriptor::switch(
                    "local",
                    "Local",
                    FieldTarget::argument("--local"),
                )),
            )
            .unwrap();
        let split = TestProfile {
            terminal_refused_effort: Some("deep"),
            listed_efforts: &["deep", "brisk"],
            ..TestProfile::full("split_effort")
        };
        registry.register(split.driver()).unwrap();
        for (name, allows_args) in [("rpc_only", true), ("no_args", false)] {
            let profile = TestProfile {
                rpc: true,
                overrides: agent_link::agent::RpcOverrides::default()
                    .with_launcher(true)
                    .with_extra_args(allows_args),
                ..TestProfile::new(name)
            };
            registry
                .register(profile.driver().without_terminal())
                .unwrap();
        }
        registry
            .register(
                TestProfile {
                    terminal_args: &["--", "operand"],
                    incompatible_args: Some(("--first", "--second")),
                    ..TestProfile::new("operands")
                }
                .driver()
                .with_field(FieldDescriptor::text(
                    "first_field",
                    "First",
                    FieldTarget::argument("--first"),
                ))
                .with_field(FieldDescriptor::switch(
                    "second_field",
                    "Second",
                    FieldTarget::argument("--second"),
                )),
            )
            .unwrap();
        let config = HostConfig::new(
            vec![RoleDescriptor::new(
                role(),
                "Author",
                RoleDefault::Instance(id("robot")),
            )],
            std::env::temp_dir().join("unused-accounts"),
            SecretBackendConfig::OsKeychain {
                service: "test".into(),
            },
        );
        let host = Host::new(config, registry).unwrap();
        let settings = AgentSettings::new(host.drivers());
        Self {
            host,
            settings,
            status: BTreeMap::new(),
        }
    }
    fn edit(&mut self, s: &str) -> &mut AgentInstanceConfig {
        self.settings.instances.get_mut(&id(s)).unwrap()
    }
    fn get(
        &self,
        target: LaunchTarget,
        transport: Transport,
        saved: &[LaunchPatch],
        once: Option<&LaunchPatch>,
    ) -> Result<ResolvedLaunch, ResolveError> {
        resolve(
            &self.host,
            &self.settings,
            target,
            transport,
            LaunchOverrides { saved, once },
            &self.status,
        )
    }
    fn launch(&self, s: &str) -> ResolvedLaunch {
        self.get(direct(s), AppSession, &[], None).unwrap()
    }
    fn keys(&self, s: &str) -> (String, String) {
        let r = self.launch(s);
        (r.binding().account_key.clone(), r.launch_key().into())
    }
    fn account(&mut self, s: &str, folder: &str) {
        let mut instance = AgentInstanceConfig::new("robot");
        instance.config_dir = Some(folder.into());
        self.settings.instances.insert(id(s), instance);
    }
}
fn choice(model: &str, effort: Option<&str>) -> Option<ModelChoice> {
    Some(ModelChoice {
        model: model.into(),
        effort: effort.map(Into::into),
    })
}
fn patch(model: &str, effort: Option<&str>) -> LaunchPatch {
    LaunchPatch {
        model_choice: Some(choice(model, effort)),
        ..Default::default()
    }
}
fn chosen(launch: &ResolvedLaunch) -> (Option<&str>, Option<&str>) {
    let record = launch.record();
    (record.model.as_deref(), record.effort.as_deref())
}

#[test]
fn the_last_choice_wins_with_its_own_effort() {
    let mut f = Fixture::new();
    f.edit("robot").model_choice = choice("base", Some("deep"));
    // Even a model that's known to support an earlier effort never gets it.
    let every: BTreeMap<_, _> = ["base", "one", "two"]
        .map(|model| (model.to_owned(), vec!["brisk".into(), "deep".into()]))
        .into();
    let none = LaunchPatch::default;
    let reset = || LaunchPatch {
        model_choice: Some(None),
        ..none()
    };
    for known in [every, BTreeMap::new()] {
        f.status.entry(id("robot")).or_default().model_efforts = known;
        for (saved, once, expected) in [
            (vec![], None, ("base", Some("deep"))),
            (vec![none()], Some(none()), ("base", Some("deep"))),
            (vec![patch("one", None)], None, ("one", None)),
            (vec![patch("base", None)], None, ("base", None)),
            (
                vec![patch("one", Some("brisk"))],
                Some(none()),
                ("one", Some("brisk")),
            ),
            (
                vec![patch("one", Some("brisk")), patch("two", None)],
                None,
                ("two", None),
            ),
            (
                vec![patch("one", Some("brisk")), patch("one", None)],
                None,
                ("one", None),
            ),
            (
                vec![patch("one", None), patch("two", Some("brisk"))],
                None,
                ("two", Some("brisk")),
            ),
            (
                vec![patch("one", Some("brisk"))],
                Some(patch("two", None)),
                ("two", None),
            ),
            (
                vec![patch("one", Some("brisk"))],
                Some(patch("one", Some("deep"))),
                ("one", Some("deep")),
            ),
            // Only a one-time null goes back to the instance's own choice.
            (
                vec![patch("one", Some("brisk")), reset()],
                None,
                ("one", Some("brisk")),
            ),
            (vec![reset()], None, ("base", Some("deep"))),
            (
                vec![patch("one", Some("brisk")), patch("two", None)],
                Some(reset()),
                ("base", Some("deep")),
            ),
        ] {
            let r = f
                .get(direct("robot"), AppSession, &saved, once.as_ref())
                .unwrap();
            assert_eq!(chosen(&r), (Some(expected.0), expected.1));
        }
    }
    // Without its own choice, going back uses the agent's default.
    f.edit("robot").model_choice = None;
    let r = f
        .get(
            direct("robot"),
            AppSession,
            &[patch("one", Some("brisk"))],
            Some(&reset()),
        )
        .unwrap();
    assert_eq!(chosen(&r), (None, None));
}

#[test]
fn an_unsupported_effort_stops_the_launch_and_is_never_changed() {
    let mut f = Fixture::new();
    f.edit("robot").model_choice = choice("base", Some("deep"));
    f.status.entry(id("robot")).or_default().model_efforts = BTreeMap::from([
        ("limited".into(), vec!["brisk".into()]),
        ("none".into(), vec![]),
    ]);
    for (model, effort, works) in [
        ("limited", Some("brisk"), true),
        ("limited", Some("deep"), false),
        ("none", Some("brisk"), false),
        ("none", None, true),
        // Nothing is known about this one, so launches decide.
        ("unknown", Some("deep"), true),
        ("unknown", Some("invalid"), false),
    ] {
        let layer = patch(model, effort);
        let earlier = patch("earlier", Some("brisk"));
        for (saved, once) in [
            (vec![layer.clone()], None),
            (vec![earlier.clone(), layer.clone()], None),
            (vec![earlier], Some(&layer)),
        ] {
            let result = f.get(direct("robot"), AppSession, &saved, once);
            if works {
                assert_eq!(chosen(&result.unwrap()), (Some(model), effort));
            } else {
                assert_eq!(result.unwrap_err(), ResolveError::UnsupportedEffort);
            }
        }
        // An instance's own choice follows the same rule.
        let mut own = Fixture::new();
        own.status.clone_from(&f.status);
        own.edit("robot").model_choice = choice(model, effort);
        let result = own.get(direct("robot"), AppSession, &[], None);
        assert_eq!(result.is_ok(), works, "{model} {effort:?}");
    }
    // Only the choice that's used is checked.
    let bad = patch("limited", Some("deep"));
    let r = f
        .get(
            direct("robot"),
            AppSession,
            &[bad.clone(), patch("limited", Some("brisk"))],
            None,
        )
        .unwrap();
    assert_eq!(chosen(&r), (Some("limited"), Some("brisk")));
    f.edit("robot").model_choice = choice("limited", Some("deep"));
    let r = f
        .get(direct("robot"), AppSession, &[patch("none", None)], None)
        .unwrap();
    assert_eq!(chosen(&r), (Some("none"), None));
}

#[test]
fn changing_saved_selection_clears_earlier_fields_even_when_role_uses_same_id() {
    let mut f = Fixture::new();
    f.edit("robot").model_choice = choice("base", None);
    let saved = LaunchPatch {
        mcp_servers: Some(Some(vec![McpServerId::new("missing").unwrap()])),
        ..patch("previous", Some("deep"))
    };
    let explicit = LaunchPatch {
        instance_id: Some(Some(id("robot"))),
        ..Default::default()
    };
    let back = LaunchPatch {
        instance_id: Some(None),
        ..Default::default()
    };
    let target = LaunchTarget::Role(role());
    for (layers, once, expected) in [
        (vec![saved.clone(), explicit.clone()], None, "base"),
        (vec![explicit.clone(), saved.clone()], Some(back), "base"),
        (
            vec![saved.clone()],
            Some(LaunchPatch {
                instance_id: explicit.instance_id.clone(),
                ..patch("new", None)
            }),
            "new",
        ),
        (
            vec![explicit.clone(), patch("previous", None), explicit.clone()],
            None,
            "previous",
        ),
        (
            vec![saved],
            Some(LaunchPatch {
                mcp_servers: Some(Some(vec![])),
                ..Default::default()
            }),
            "previous",
        ),
    ] {
        let r = f
            .get(target.clone(), AppSession, &layers, once.as_ref())
            .unwrap();
        assert_eq!(r.record().model.as_deref(), Some(expected));
        assert!(r.record().mcp_server_ids.is_empty());
    }
    let missing = LaunchPatch {
        mcp_servers: Some(Some(vec![McpServerId::new("missing").unwrap()])),
        ..Default::default()
    };
    assert!(
        f.get(
            target.clone(),
            AppSession,
            std::slice::from_ref(&missing),
            None
        )
        .is_err()
    );
    let reset = LaunchPatch {
        mcp_servers: Some(None),
        ..Default::default()
    };
    assert!(f.get(target, AppSession, &[missing], Some(&reset)).is_ok());
}

#[test]
fn selection_and_transport_errors_never_substitute_a_different_instance() {
    let mut f = Fixture::new();
    for agent in [
        "claude",
        "codex",
        "opencode",
        "pi",
        "antigravity",
        "cursor",
        "robot",
    ] {
        assert!(f.get(direct(agent), Terminal, &[], None).is_ok());
        assert_eq!(
            f.get(direct(agent), AppSession, &[], None).is_ok(),
            agent != "cursor"
        );
    }
    f.settings.roles.insert(role(), id("cursor"));
    assert!(
        f.get(LaunchTarget::Role(role()), Terminal, &[], None)
            .is_err()
    );
    assert!(
        f.get(direct("cursor"), Terminal, &[LaunchPatch::default()], None)
            .is_err()
    );
    f.settings
        .instances
        .insert(id("lost"), AgentInstanceConfig::new("lost"));
    f.edit("claude").enabled = false;
    for (agent, reason) in [
        ("gone", "instance"),
        ("lost", "driver"),
        ("claude", "disabled"),
    ] {
        f.settings.roles.insert(role(), id(agent));
        for target in [direct(agent), LaunchTarget::Role(role())] {
            assert!(
                f.get(target, AppSession, &[], None)
                    .unwrap_err()
                    .to_string()
                    .contains(reason)
            );
        }
    }
    assert!(
        f.get(
            LaunchTarget::Role(RoleId::new("absent").unwrap()),
            AppSession,
            &[],
            None
        )
        .is_err()
    );
    f.edit("opencode").model_choice = choice("private-marker", None);
    assert!(f.get(direct("opencode"), Terminal, &[], None).is_err());
    f.status.entry(id("robot")).or_default().installed = Some(false);
    assert!(f.get(direct("robot"), AppSession, &[], None).is_err());
}

#[test]
fn saved_driver_problems_name_every_setting_and_stay_local() {
    let mut f = Fixture::new();
    f.account(ACCOUNT, "/unread/account");
    let i = f.edit(ACCOUNT);
    i.environment = ["LOGIN", "ROBOT_HOME"]
        .map(|k| NamedValue::new(k, StoredValue::plain(PRIVATE)))
        .into();
    i.driver_fields
        .insert("identity".into(), StoredValue::plain(PRIVATE));
    f.settings.roles.insert(role(), id(ACCOUNT));
    for target in [LaunchTarget::Role(role()), direct(ACCOUNT)] {
        let err = f.get(target, Terminal, &[], None).unwrap_err();
        for key in ["LOGIN", "ROBOT_HOME", "identity"] {
            assert!(err.to_string().contains(key));
        }
        assert!(!format!("{err:?}{err}").contains(PRIVATE));
    }
    f.edit("robot")
        .environment
        .push(NamedValue::new("LOGIN", StoredValue::plain(PRIVATE)));
    assert!(f.get(direct("robot"), Terminal, &[], None).is_ok());
    for (agent, var) in [
        ("robot", "ROBOT_HOME"),
        ("claude", "CLAUDE_CODE_AUTO_COMPACT_WINDOW"),
        ("cursor", "CURSOR_API_KEY"),
        ("robot", "SHLVL"),
    ] {
        f.edit(agent).environment = vec![NamedValue::new(var, StoredValue::plain(PRIVATE))];
        let err = f.get(direct(agent), Terminal, &[], None).unwrap_err();
        assert!(err.to_string().contains(var));
        assert!(!err.to_string().contains(PRIVATE));
    }
}

#[derive(Default)]
struct NeverSecrets(std::sync::atomic::AtomicUsize);
impl SecretStore for NeverSecrets {
    fn get(&self, _: &SecretId) -> Result<SecretValue, SecretError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        panic!("unexpected secret read")
    }
    fn put(&self, _: &SecretId, _: &SecretValue) -> Result<(), SecretError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        panic!("unexpected secret write")
    }
    fn delete(&self, _: &SecretId) -> Result<SecretDeletion, SecretError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        panic!("unexpected secret deletion")
    }
}

#[test]
fn argument_conflicts_reject_both_the_launch_and_the_edit_without_writing() {
    let mut f = Fixture::new();
    for (agent, args, name) in [
        ("claude", "'private-marker", "quot"),
        ("claude", "--verbose #'private-marker", "quot"),
        ("claude", "#archive --model=private-marker", "--model"),
        ("robot", "-n5", "-n"),
        ("robot", "\"private-marker", "quot"),
        ("claude", "--model=private-marker", "--model"),
        (
            "codex",
            "-c 'model_provider=private-marker'",
            "model_provider",
        ),
        ("claude", "'--autocompact'=private-marker", "--autocompact"),
        ("claude", "--autocompact private-marker", "--autocompact"),
        ("robot", "--detail=private-marker", "--detail"),
        ("robot", "--owned", "--owned"),
        ("robot", "--opaque=private-marker", "extra arguments"),
    ] {
        f.edit(agent).extra_args = Some(args.into());
        let err = f.get(direct(agent), Terminal, &[], None).unwrap_err();
        assert!(err.to_string().contains(name), "{err}");
        assert!(!format!("{err:?}{err}").contains(PRIVATE));
        let repo = MemoryRepository::with_row(9, serde_json::to_string(&f.settings).unwrap());
        let store = SettingsStore::new(f.host.clone(), repo.clone()).with_secret_store(
            Arc::new(NeverSecrets::default()),
            Arc::new(SystemSecretClock),
        );
        let ctx = MutationContext::new(f.host.drivers(), None, |_| None);
        let change = |value: Value| {
            MutationRequest::from_json(json!({"expected_revision":9,"mutation":{
            "type":"set_instance_extra_args","instance_id":agent,"value":value}}))
            .unwrap()
        };
        let before = repo.row();
        let err = store.mutate(change(json!(args)), &ctx).unwrap_err();
        assert!(err.to_string().contains(name), "{err}");
        assert!(!format!("{err:?}{err}").contains(PRIVATE));
        assert_eq!(repo.row(), before);
        // Repair this setting even if a different instance has a saved problem.
        store.mutate(change(Value::Null), &ctx).unwrap();
    }
}

#[test]
fn wrapped_builtin_argument_errors_hide_private_values() {
    let registry = DriverRegistry::builtin_wrapped(Platform::new("fixture", "cpu"), |profile| {
        if profile.id() == "pi" {
            Arc::new(TestProfile {
                private_arg_error: Some("--opaque="),
                ..TestProfile::full("pi")
            })
        } else {
            profile
        }
    });
    let mut f = Fixture::with_builtins(registry);
    let args = format!("--opaque={PRIVATE}");
    f.edit("pi").extra_args = Some(args.clone());
    let problem = ArgumentProblem::Conflict("the registered agent refuses these arguments".into());
    for transport in [AppSession, Terminal] {
        assert_eq!(
            f.get(direct("pi"), transport, &[], None).unwrap_err(),
            ResolveError::Arguments(problem.clone())
        );
    }

    let repo = MemoryRepository::with_row(9, serde_json::to_string(&f.settings).unwrap());
    let store = SettingsStore::new(f.host.clone(), repo);
    let snapshot = SnapshotPublisher::with_epoch("test")
        .publish(store.host(), || {
            Ok::<_, LoadError>(ObservedSettings::new(store.load()?, true))
        })
        .unwrap();
    let AgentSettingsSnapshot::Ready(snapshot) = snapshot else {
        panic!("expected ready settings");
    };
    let pi = snapshot
        .instances
        .iter()
        .find(|row| row.id == id("pi"))
        .unwrap();
    assert_eq!(pi.previews.len(), 2);
    for preview in pi.previews.values() {
        assert!(matches!(
            preview,
            PreviewSnapshot::Error { code: PreviewErrorCode::ExtraArguments, message }
                if !message.contains(PRIVATE)
        ));
    }

    let err = edit_extra(&f, "pi", Some(&args)).unwrap_err();
    assert!(matches!(
        &err,
        MutationError::Rejected {
            problem: ChangeProblem::Arguments(rejected), ..
        } if *rejected == problem
    ));
    let ui = AgentSettingsError::from_mutation(&err).unwrap();
    assert_eq!(ui.code, ErrorCode::Invalid);
    assert_eq!(ui.field.as_deref(), Some("extra_args"));
    assert!(!serde_json::to_string(&ui).unwrap().contains(PRIVATE));

    // The other built-ins passed through unchanged and keep their specific diagnostics.
    f.edit("claude").extra_args = Some(format!("--model={PRIVATE}"));
    let err = f.get(direct("claude"), Terminal, &[], None).unwrap_err();
    assert!(err.to_string().contains("--model"));
    assert!(!format!("{err:?}{err}").contains(PRIVATE));
}

#[test]
fn quoted_words_records_previews_and_chips_are_independent_of_secret_storage() {
    let mut f = Fixture::new();
    let i = f.edit("claude");
    i.program = Some("chosen-cli".into());
    i.extra_args = Some("--add-dir 'private-marker folder'".into());
    i.environment = vec![
        NamedValue::new("VISIBLE_NAME", StoredValue::plain(PRIVATE)),
        NamedValue::new("TOKEN", secret("secret_ref")),
    ];
    i.driver_fields
        .insert("auto_compact_window".into(), StoredValue::plain("100000"));
    f.status.entry(id("claude")).or_default().cli_version = Some("1.2.3".into());
    for transport in [AppSession, Terminal] {
        for (model, effort, left) in [
            (None, None, vec![]),
            (Some("sample"), None, vec![None]),
            // Removing the effort keeps its model.
            (
                Some("sample"),
                Some("high"),
                vec![None, choice("sample", None)],
            ),
        ] {
            f.edit("claude").model_choice = model.and_then(|model| choice(model, effort));
            let repo = MemoryRepository::with_row(3, serde_json::to_string(&f.settings).unwrap());
            let secrets = Arc::new(NeverSecrets::default());
            let store = SettingsStore::new(f.host.clone(), repo)
                .with_secret_store(secrets.clone(), Arc::new(SystemSecretClock));
            let LoadedSettings::Ready { settings, .. } = store.load().unwrap() else {
                panic!("expected ready settings")
            };
            let r = resolve(
                &f.host,
                &settings,
                direct("claude"),
                transport,
                LaunchOverrides::default(),
                &f.status,
            )
            .unwrap();
            assert_eq!(r.extra_args(), ["--add-dir", "private-marker folder"]);
            assert_eq!(
                serde_json::to_value(r.record()).unwrap(),
                json!({
                "instance_id":"claude","driver_id":"claude","cli_version":"1.2.3","model":model,"effort":effort,
                "env_keys":["TOKEN","VISIBLE_NAME"],"mcp_server_ids":[]})
            );
            assert_eq!(secrets.0.load(std::sync::atomic::Ordering::SeqCst), 0);
            let preview = r.preview();
            assert_eq!(preview.program, "chosen-cli");
            assert!(preview.args.iter().any(|a| a == "--autocompact"));
            assert!(preview.env_keys.iter().any(|k| k == "TOKEN"));
            let shown = format!("{r:?} {} {}", json!(preview), json!(r.record()));
            for hidden in [PRIVATE, "--add-dir", "secret_ref"] {
                assert!(!shown.contains(hidden));
            }
            assert_eq!(preview.chips.len(), left.len());
            for (chip, left) in preview.chips.iter().zip(left) {
                assert!(!chip.text.is_empty() && !chip.tooltip.is_empty());
                let mutation = json!(&chip.remove);
                let value = left
                    .as_ref()
                    .map(|it| json!({"model":it.model,"effort":null}));
                let expected = json!({"type":"set_instance_model_choice","instance_id":"claude","value":value});
                assert_eq!(mutation, expected);
                let request =
                    MutationRequest::from_json(json!({"expected_revision":3,"mutation":mutation}))
                        .unwrap();
                // Each chip is independently executable at the original revision.
                let repo = MemoryRepository::with_row(3, serde_json::to_string(&settings).unwrap());
                let store = SettingsStore::new(f.host.clone(), repo);
                let outcome = store
                    .mutate(
                        request,
                        &MutationContext::new(f.host.drivers(), None, |_| None),
                    )
                    .unwrap();
                let changed = &outcome.settings.instances[&id("claude")];
                assert_eq!(changed.model_choice, left);
            }
        }
    }
    f.edit("robot").extra_args =
        Some(r#"--flag a' b'" c" "" escaped\ space 'literal $HOME' tail\ "#.into());
    assert_eq!(
        f.launch("robot").extra_args(),
        [
            "--flag",
            "a b c",
            "",
            "escaped space",
            "literal $HOME",
            "tail "
        ]
    );
}

#[test]
fn account_decisions_and_peer_paths_are_scoped_to_the_selected_instance() {
    let mut f = Fixture::new();
    f.account(ACCOUNT, "/exact/./account/");
    f.account(OTHER, "/private-marker/off/");
    f.edit(OTHER).enabled = false;
    f.edit("claude").config_dir = Some("/other-driver/".into());
    for (version, decision) in [
        (Some("2.0"), AccountDecision::Tested),
        (Some("2.1"), AccountDecision::Untested),
        (Some("1.9"), AccountDecision::Blocked(AccountBlock::TooOld)),
        (
            None,
            AccountDecision::Blocked(AccountBlock::UnreadableVersion),
        ),
    ] {
        f.status.entry(id(ACCOUNT)).or_default().cli_version = version.map(String::from);
        let r = f.launch(ACCOUNT);
        assert_eq!(r.account_decision(), Some(decision));
        assert!(decision.allows(AccountAction::CheckVersion));
        assert_eq!(
            r.account_decision()
                .unwrap()
                .allows(AccountAction::StartAppSession),
            !matches!(decision, AccountDecision::Blocked(_))
        );
        assert_eq!(
            r.peer_folders(),
            [None, Some("/private-marker/off/".into())]
        );
        assert!(!format!("{r:?} {} {}", json!(r.record()), json!(r.preview())).contains(PRIVATE));
    }
    let before = f.keys(ACCOUNT);
    f.edit("robot").config_dir = Some("/main/./".into());
    f.edit(OTHER).config_dir = Some("/another//folder/".into());
    assert_eq!(before, f.keys(ACCOUNT));
    assert_eq!(
        f.launch(ACCOUNT).peer_folders(),
        [Some("/main/./".into()), Some("/another//folder/".into())]
    );
    assert!(f.launch("robot").peer_folders().is_empty());
    assert_eq!(f.launch("robot").account_decision(), None);
}

#[test]
fn keys_cover_effective_inputs_are_unambiguous_and_ignore_appearance_and_order() {
    let mut f = Fixture::new();
    f.edit("robot").environment = vec![
        NamedValue::new("API_KEY", secret("first")),
        NamedValue::new("ENDPOINT", StoredValue::plain("first")),
    ];
    f.edit("robot")
        .driver_fields
        .insert("identity".into(), secret("identity_a"));
    let base = f.settings.clone();
    let before = f.keys("robot");
    for key in [&before.0, &before.1] {
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    for (change, binding, launch) in [
        ("inherit", true, true),
        ("folder", true, true),
        ("routing", true, true),
        ("routing_secret", true, true),
        ("field_secret", true, true),
        ("api_key", false, true),
        ("new_env", false, true),
        ("args", false, true),
        ("program", false, true),
        ("model_provider", false, true),
        ("field_arg", false, true),
        ("appearance", false, false),
        ("order", false, false),
    ] {
        f.settings = base.clone();
        let i = f.edit("robot");
        match change {
            "inherit" => i.inherit_credentials = Some(false),
            "folder" => i.config_dir = Some("/unread/./".into()),
            "routing" => i.environment[1].value = StoredValue::plain("second"),
            "routing_secret" => i.environment[1].value = secret("first"),
            "field_secret" => {
                i.driver_fields
                    .insert("identity".into(), secret("identity_b"));
            }
            "api_key" => i.environment[0].value = secret("second"),
            "new_env" => i
                .environment
                .push(NamedValue::new("OTHER", StoredValue::plain("first"))),
            "args" => i.extra_args = Some("--extra".into()),
            "program" => i.program = Some("other".into()),
            "model_provider" => i.model_choice = choice("vendor/new", None),
            "field_arg" => {
                i.driver_fields
                    .insert("detail".into(), StoredValue::plain("abc"));
            }
            "appearance" => {
                i.display_name = Some("new name".into());
                i.accent_color = Some("#123456".into());
                i.custom_models.push("other".into());
            }
            "order" => i.environment.reverse(),
            _ => unreachable!(),
        }
        let after = f.keys("robot");
        assert_eq!(
            (before.0 != after.0, before.1 != after.1),
            (binding, launch),
            "{change}"
        );
    }
    f.edit("robot").model_choice = choice("vendor/a", None);
    let model = f.keys("robot");
    f.edit("robot").model_choice = choice("vendor-b/a", None);
    let provider = f.keys("robot");
    assert_eq!(model.0, provider.0);
    assert_ne!(model.1, provider.1);
    f.edit("robot").model_choice = choice("vendor-b/a", Some("brisk"));
    let effort = f.keys("robot");
    assert_eq!(provider.0, effort.0);
    assert_ne!(provider.1, effort.1);
    let terminal = f.get(direct("robot"), Terminal, &[], None).unwrap();
    assert_ne!(terminal.launch_key(), effort.1);
    f.edit("robot").extra_args = Some("ab c".into());
    let words = f.keys("robot");
    f.edit("robot").extra_args = Some("a bc".into());
    assert_ne!(words.1, f.keys("robot").1);
    f.edit("robot").config_dir = Some("/unread/folder".into());
    let path = f.keys("robot");
    f.edit("robot").config_dir = Some("/unread/./folder".into());
    assert_ne!(path.0, f.keys("robot").0);
}

#[test]
fn profiles_check_actual_transport_arguments_and_real_field_values() {
    let mut f = Fixture::new();
    f.edit("robot").extra_args = Some("--terminal-only=private-marker".into());
    assert!(f.get(direct("robot"), Terminal, &[], None).is_ok());
    let err = f.get(direct("robot"), AppSession, &[], None).unwrap_err();
    assert!(!format!("{err:?}{err}").contains(PRIVATE));
    f.edit("robot").extra_args = None;
    f.edit("robot")
        .driver_fields
        .insert("detail".into(), StoredValue::plain("--owned"));
    let err = f.get(direct("robot"), Terminal, &[], None).unwrap_err();
    assert!(err.to_string().contains("detail"));
    assert!(!err.to_string().contains("--owned"));
}

#[test]
fn layers_switch_to_the_new_instances_defaults_and_status() {
    let mut f = Fixture::new();
    f.edit("robot").model_choice = choice("old-model", None);
    f.edit("claude").model_choice = choice("new-model", Some("high"));
    for (instance, version) in [("robot", "2.0"), ("claude", "1.2.3")] {
        f.status.entry(id(instance)).or_default().cli_version = Some(version.into());
    }
    let previous = patch("earlier", Some("deep"));
    let choose = LaunchPatch {
        instance_id: Some(Some(id("claude"))),
        ..Default::default()
    };
    let selected = f
        .get(
            LaunchTarget::Role(role()),
            AppSession,
            &[previous.clone(), choose.clone()],
            None,
        )
        .unwrap();
    let record = selected.record();
    assert_eq!(record.instance_id, id("claude"));
    assert_eq!(
        (
            record.model.as_deref(),
            record.effort.as_deref(),
            record.cli_version.as_deref()
        ),
        (Some("new-model"), Some("high"), Some("1.2.3"))
    );
    let explicit = LaunchPatch {
        instance_id: choose.instance_id,
        ..patch("mine", Some("low"))
    };
    let selected = f
        .get(
            LaunchTarget::Role(role()),
            AppSession,
            &[previous, explicit],
            None,
        )
        .unwrap();
    assert_eq!(
        (
            selected.record().model.as_deref(),
            selected.record().effort.as_deref()
        ),
        (Some("mine"), Some("low"))
    );
}

#[test]
fn resolved_environment_folder_and_keys_use_effective_account_defaults() {
    let mut f = Fixture::new();
    f.account(ACCOUNT, "/unread/./account/");
    f.edit(ACCOUNT).environment = vec![NamedValue::new("API_KEY", secret("key_id"))];
    f.edit(ACCOUNT)
        .driver_fields
        .insert("identity".into(), secret("identity_a"));
    f.edit(ACCOUNT)
        .driver_fields
        .insert("detail".into(), StoredValue::plain("100"));
    let result = f.launch(ACCOUNT);
    assert_eq!(result.config_dir(), Some("/unread/./account/"));
    assert_eq!(result.environment()["IDENTITY"], secret("identity_a"));
    assert_eq!(result.field_args(), ["--detail", "100"]);
    assert_eq!(
        result.record().env_keys,
        ["API_KEY", "IDENTITY", "ROBOT_HOME"]
    );
    assert!(!result.inherit_credentials());
    assert!(f.launch("robot").inherit_credentials());
    let before = f.keys(ACCOUNT);
    let fields = std::mem::take(&mut f.edit(ACCOUNT).driver_fields);
    f.edit(ACCOUNT)
        .driver_fields
        .extend(fields.into_iter().rev());
    f.edit(ACCOUNT).inherit_credentials = Some(false);
    assert_eq!(f.keys(ACCOUNT), before);
    f.edit(ACCOUNT).inherit_credentials = Some(true);
    let after = f.keys(ACCOUNT);
    assert_ne!(before.0, after.0);
    assert_ne!(before.1, after.1);
    assert!(!result.inherit_credentials());
    // References include their store. Different backends may have an entry with the same ID.
    let mut replaced = secret("identity_a");
    if let StoredValue::Secret { reference } = &mut replaced {
        reference.backend = SecretBackendKind::PlaintextFile;
    }
    f.edit(ACCOUNT)
        .driver_fields
        .insert("identity".into(), replaced);
    assert_ne!(after.0, f.keys(ACCOUNT).0);
}

#[test]
fn chips_are_only_for_the_instances_own_choice() {
    let mut f = Fixture::new();
    f.edit("robot").model_choice = choice("base", Some("deep"));
    for (saved, once, chips) in [
        (vec![], None, 2),
        (vec![LaunchPatch::default()], None, 2),
        (vec![patch("chosen", Some("brisk"))], None, 0),
        (vec![patch("base", None)], None, 0),
        // An explicitly pinned value survives clearing the identical instance setting.
        (vec![patch("base", Some("deep"))], None, 0),
        (
            vec![patch("chosen", Some("brisk"))],
            Some(LaunchPatch {
                model_choice: Some(None),
                ..Default::default()
            }),
            2,
        ),
    ] {
        let r = f
            .get(direct("robot"), AppSession, &saved, once.as_ref())
            .unwrap();
        assert_eq!(r.preview().chips.len(), chips);
    }
}

#[test]
fn an_argument_edit_needs_a_transport_that_can_use_it() {
    let mut f = Fixture::new();
    for (agent, args, name) in [
        ("no_args", "--some=private-marker", "extra arguments"),
        ("rpc_only", "--", "--"),
        ("claude", "-- hello", "--"),
    ] {
        f.edit(agent).extra_args = Some(args.into());
        let err = f.get(direct(agent), AppSession, &[], None).unwrap_err();
        assert!(err.to_string().contains(name), "{err}");
        let repo = MemoryRepository::with_row(9, serde_json::to_string(&f.settings).unwrap());
        let store = SettingsStore::new(f.host.clone(), repo.clone());
        let before = repo.row();
        let change = MutationRequest::from_json(json!({"expected_revision":9,"mutation":{
            "type":"set_instance_extra_args","instance_id":agent,"value":args}}))
        .unwrap();
        let err = store
            .mutate(
                change,
                &MutationContext::new(f.host.drivers(), None, |_| None),
            )
            .unwrap_err();
        assert!(err.to_string().contains(name), "{err}");
        assert!(!format!("{err:?}{err}").contains(PRIVATE));
        assert_eq!(repo.row(), before);
    }
}

#[test]
fn literal_hash_survives_an_edit_and_both_launch_transports() {
    let f = Fixture::new();
    let repo = MemoryRepository::with_row(9, serde_json::to_string(&f.settings).unwrap());
    let store = SettingsStore::new(f.host.clone(), repo);
    let args = r#"--add-dir /shared #archive --verbose '#a' \#b "c\#d""#;
    let change = MutationRequest::from_json(json!({"expected_revision":9,"mutation":{
        "type":"set_instance_extra_args","instance_id":"claude","value":args}}))
    .unwrap();
    let saved = store
        .mutate(
            change,
            &MutationContext::new(f.host.drivers(), None, |_| None),
        )
        .unwrap();
    for transport in [AppSession, Terminal] {
        let r = resolve(
            &f.host,
            &saved.settings,
            direct("claude"),
            transport,
            Default::default(),
            &f.status,
        )
        .unwrap();
        assert_eq!(
            r.extra_args(),
            [
                "--add-dir",
                "/shared",
                "#archive",
                "--verbose",
                "#a",
                "#b",
                r"c\#d"
            ]
        );
    }
}

#[test]
fn pinned_follow_ups_replay_original_selections_after_role_reassignment() {
    for reset in [false, true] {
        let mut f = Fixture::new();
        f.edit("robot").model_choice = choice("base", Some("brisk"));
        let target = LaunchTarget::Role(role());
        let explicit = LaunchPatch {
            instance_id: Some(Some(id("robot"))),
            ..Default::default()
        };
        let back = LaunchPatch {
            instance_id: Some(None),
            ..Default::default()
        };
        let saved = if reset {
            vec![LaunchPatch {
                instance_id: explicit.instance_id,
                ..patch("other", Some("deep"))
            }]
        } else {
            vec![patch("other", Some("deep")), explicit]
        };
        let changes = LaunchOverrides {
            saved: &saved,
            once: reset.then_some(&back),
        };
        let first = resolve(
            &f.host,
            &f.settings,
            target.clone(),
            AppSession,
            changes,
            &f.status,
        )
        .unwrap();
        assert_eq!(first.record().model.as_deref(), Some("base"));
        assert_eq!(first.record().effort.as_deref(), Some("brisk"));
        f.settings.roles.insert(role(), id("claude"));
        let again = resolve_pinned(
            &f.host,
            &f.settings,
            target.clone(),
            &first.record().instance_id,
            AppSession,
            changes,
            &f.status,
        )
        .unwrap();
        assert_eq!(first.record(), again.record());
        assert_eq!(first.binding(), again.binding());
        assert_eq!(first.launch_key(), again.launch_key());
        if !reset {
            assert!(matches!(
                resolve_pinned(
                    &f.host,
                    &f.settings,
                    target,
                    &id("claude"),
                    AppSession,
                    changes,
                    &f.status
                ),
                Err(ResolveError::PinnedInstanceMismatch)
            ));
        }
    }
}

#[test]
fn only_active_routing_switches_affect_the_command_and_keys() {
    for key in ["flag", "env_flag"] {
        let mut f = Fixture::new();
        let blank = f.keys("robot");
        for on in [true, false] {
            f.edit("robot")
                .driver_fields
                .insert(key.into(), StoredValue::plain(on));
            let r = f.launch("robot");
            assert_eq!(r.binding().account_key != blank.0, on);
            assert_eq!(r.launch_key() != blank.1, on);
            assert_eq!(
                r.field_args().contains(&"--flag-route".into()),
                on && key == "flag"
            );
            assert_eq!(
                r.environment().get("ROUTE_FLAG"),
                (on && key == "env_flag")
                    .then(|| StoredValue::plain("1"))
                    .as_ref()
            );
        }
    }
}

#[test]
fn an_instance_has_the_binding_that_its_launches_would_have() {
    let mut f = Fixture::new();
    f.account(ACCOUNT, "/accounts/one");
    let current = |f: &Fixture, s: &str| instance_binding(&f.host, &f.settings, &id(s));
    for s in ["robot", ACCOUNT] {
        let mut seen = std::collections::BTreeSet::new();
        for edit in [
            (|_| {}) as fn(&mut AgentInstanceConfig),
            |i| i.config_dir = Some("/accounts/two".into()),
            |i| i.inherit_credentials = Some(false),
            |i| i.inherit_credentials = Some(true),
            |i| {
                i.environment
                    .push(NamedValue::new("ENDPOINT", secret("endpoint")))
            },
            |i| {
                i.driver_fields
                    .insert("flag".into(), StoredValue::plain(true));
            },
        ] {
            edit(f.edit(s));
            let binding = current(&f, s).unwrap();
            assert_eq!(&binding, f.launch(s).binding());
            seen.insert(binding.account_key);
        }
        assert!(seen.len() >= 5, "{s}: {seen:?}");

        // No launch can use these, but they aren't part of the binding.
        let before = current(&f, s).unwrap();
        let instance = f.edit(s);
        instance.extra_args = Some("--owned".into());
        instance.model_choice = choice("base", Some("unavailable"));
        instance.program = Some("two words".into());
        assert!(f.get(direct(s), AppSession, &[], None).is_err());
        assert_eq!(current(&f, s), Ok(before.clone()));
        // A different account is still noticed.
        f.edit(s).config_dir = Some("/accounts/three".into());
        assert_ne!(current(&f, s).unwrap(), before);
    }
}

#[test]
fn an_instance_that_cannot_be_used_has_no_binding() {
    let mut f = Fixture::new();
    let current = |f: &Fixture, s: &str| instance_binding(&f.host, &f.settings, &id(s));
    f.edit("robot").enabled = false;
    assert_eq!(current(&f, "robot"), Err(ResolveError::Disabled));
    f.edit("robot").enabled = true;
    f.edit("robot").driver_id = "unknown".into();
    assert_eq!(current(&f, "robot"), Err(ResolveError::Unavailable));
    f.settings.instances.remove(&id("robot"));
    let missing = ResolveError::MissingInstance(id("robot"));
    assert_eq!(current(&f, "robot"), Err(missing));
}

#[test]
fn combined_field_and_operator_args_obey_the_profile_on_both_transports() {
    let mut f = Fixture::new();
    f.edit("robot")
        .driver_fields
        .insert("detail".into(), StoredValue::plain(PRIVATE));
    let err = edit_extra(&f, "robot", Some("--alternate")).unwrap_err();
    assert!(!format!("{err:?}{err}").contains(PRIVATE));
    f.edit("robot").extra_args = Some("--alternate".into());
    for transport in [Terminal, AppSession] {
        let err = f.get(direct("robot"), transport, &[], None).unwrap_err();
        assert!(matches!(
            err,
            ResolveError::Arguments(ArgumentProblem::Conflict(_))
        ));
        assert!(!format!("{err:?}{err}").contains(PRIVATE));
    }
}

/// The other order: a field can't be set to arguments that the saved extra arguments
/// conflict with. A conflict that's already saved doesn't stop other field edits.
#[test]
fn field_edits_obey_the_profile_with_saved_operator_args() {
    let mut f = Fixture::new();
    f.settings = edit_extra(&f, "robot", Some("--alternate"))
        .unwrap()
        .settings;
    let err = edit_field(&f, "robot", "detail", json!(PRIVATE)).unwrap_err();
    let MutationError::Rejected { place, problem } = &err else {
        panic!("{err:?}");
    };
    let field = SettingsPlace::Instance {
        id: id("robot"),
        field: "driver_fields",
    };
    assert_eq!(*place, field);
    assert!(matches!(
        problem,
        ChangeProblem::Arguments(ArgumentProblem::Conflict(_))
    ));
    assert!(!format!("{err:?}{err}").contains(PRIVATE));
    // Fields that don't conflict, and a switch that's off, are still saved.
    f.settings = edit_field(&f, "robot", "number", json!("5"))
        .unwrap()
        .settings;
    f.settings = edit_field(&f, "robot", "flag", json!(false))
        .unwrap()
        .settings;
    assert!(f.get(direct("robot"), Terminal, &[], None).is_ok());
    // Saved anyway, the conflict is for the extra arguments or that field to fix.
    f.edit("robot")
        .driver_fields
        .insert("detail".into(), StoredValue::plain(PRIVATE));
    f.settings = edit_field(&f, "robot", "number", json!("6"))
        .unwrap()
        .settings;
    assert!(edit_field(&f, "robot", "detail", json!("other")).is_err());
    f.settings = edit_extra(&f, "robot", None).unwrap().settings;
    f.settings = edit_field(&f, "robot", "detail", json!("other"))
        .unwrap()
        .settings;
    assert!(f.get(direct("robot"), Terminal, &[], None).is_ok());
}

#[test]
fn transport_specific_instance_defaults_apply_only_where_supported() {
    let mut f = Fixture::new();
    let i = f.edit("asymmetric");
    i.model_choice = choice("chosen", Some("deep"));
    i.driver_fields
        .insert("local".into(), StoredValue::plain(true));
    let terminal = f.get(direct("asymmetric"), Terminal, &[], None).unwrap();
    assert_eq!(terminal.record().model.as_deref(), Some("chosen"));
    assert_eq!(terminal.record().effort.as_deref(), Some("deep"));
    assert_eq!(terminal.field_args(), ["--local"]);
    let app = f.launch("asymmetric");
    assert_eq!(app.record().model, None);
    assert_eq!(app.record().effort, None);
    assert!(app.field_args().is_empty());
    assert!(app.preview().chips.is_empty());
    for (layer, error) in [
        (patch("chosen", None), ResolveError::UnsupportedModel),
        (
            patch("chosen", Some("deep")),
            ResolveError::UnsupportedEffort,
        ),
    ] {
        assert_eq!(
            f.get(direct("asymmetric"), AppSession, &[layer], None)
                .unwrap_err(),
            error
        );
    }
    f.edit("asymmetric").model_choice = choice("chosen", Some("unavailable"));
    for transport in [AppSession, Terminal] {
        assert_eq!(
            f.get(direct("asymmetric"), transport, &[], None)
                .unwrap_err(),
            ResolveError::UnsupportedEffort
        );
    }
}

#[test]
fn only_an_instances_own_choice_can_leave_out_another_transports_effort() {
    let mut f = Fixture::new();
    f.edit("split_effort").model_choice = choice("base", Some("deep"));
    let get = |f: &Fixture, transport, saved: &[LaunchPatch]| {
        let launch = f.get(direct("split_effort"), transport, saved, None)?;
        let (model, effort) = chosen(&launch);
        let choice = (model.map(String::from), effort.map(String::from));
        Ok::<_, ResolveError>((choice, launch.preview().chips.len()))
    };
    let pair = |effort: Option<&str>| (Some("base".to_owned()), effort.map(String::from));
    assert_eq!(get(&f, AppSession, &[]), Ok((pair(Some("deep")), 2)));
    // There's nothing to remove from this launch except the model.
    assert_eq!(get(&f, Terminal, &[]), Ok((pair(None), 1)));
    // Even the same choice has to work as a whole in a layer.
    let layer = [patch("base", Some("deep"))];
    assert_eq!(get(&f, AppSession, &layer), Ok((pair(Some("deep")), 0)));
    let error = Err(ResolveError::UnsupportedEffort);
    assert_eq!(get(&f, Terminal, &layer), error);

    // If the model is known not to support it, it's wrong wherever it would be used.
    let status = f.status.entry(id("split_effort")).or_default();
    status.model_efforts = BTreeMap::from([("base".into(), vec!["brisk".into()])]);
    assert_eq!(get(&f, AppSession, &[]), error);
    f.edit("split_effort").model_choice = choice("base", Some("brisk"));
    for transport in [AppSession, Terminal] {
        assert_eq!(get(&f, transport, &[]), Ok((pair(Some("brisk")), 2)));
    }
}

#[test]
fn null_saved_selection_choice_and_servers_inherit() {
    let f = Fixture::new();
    let mut chosen = LaunchPatch {
        instance_id: Some(Some(id("robot"))),
        mcp_servers: Some(Some(vec![])),
        ..patch("chosen", Some("deep"))
    };
    let nulls = LaunchPatch {
        instance_id: Some(None),
        model_choice: Some(None),
        mcp_servers: Some(None),
    };
    let r = f
        .get(
            direct("claude"),
            AppSession,
            &[chosen.clone(), nulls.clone()],
            None,
        )
        .unwrap();
    assert_eq!(r.record().instance_id, id("robot"));
    assert_eq!(r.record().model.as_deref(), Some("chosen"));
    assert_eq!(r.record().effort.as_deref(), Some("deep"));
    assert!(r.record().mcp_server_ids.is_empty());
    chosen.mcp_servers = Some(Some(vec![McpServerId::new("one").unwrap()]));
    assert_eq!(
        f.get(direct("claude"), AppSession, &[chosen, nulls], None)
            .unwrap_err(),
        ResolveError::UnsupportedMcp
    );
}

fn edit_extra(
    f: &Fixture,
    agent: &str,
    value: Option<&str>,
) -> Result<MutationOutcome, MutationError> {
    edit(
        f,
        json!({"type":"set_instance_extra_args","instance_id":agent,"value":value}),
    )
}

fn edit_field(
    f: &Fixture,
    agent: &str,
    key: &str,
    value: Value,
) -> Result<MutationOutcome, MutationError> {
    edit(
        f,
        json!({"type":"set_instance_driver_field","instance_id":agent,"key":key,
            "value":{"op":"set","value":value}}),
    )
}

/// Exercise the public editor against the current fixture at revision 9.
fn edit(f: &Fixture, mutation: Value) -> Result<MutationOutcome, MutationError> {
    let repo = MemoryRepository::with_row(9, serde_json::to_string(&f.settings).unwrap());
    let before = repo.row();
    let change =
        MutationRequest::from_json(json!({"expected_revision":9,"mutation":mutation})).unwrap();
    let outcome = SettingsStore::new(f.host.clone(), repo.clone()).mutate(
        change,
        &MutationContext::new(f.host.drivers(), None, |_| None),
    );
    if outcome.is_err() {
        assert_eq!(repo.row(), before);
    }
    outcome
}

#[test]
fn terminal_separator_edits_and_launches_respect_trailing_operands() {
    let mut f = Fixture::new();
    for agent in ["cursor", "claude", "operands"] {
        let args = "-- hello";
        match agent {
            "cursor" => f.settings = edit_extra(&f, agent, Some(args)).unwrap().settings,
            _ => {
                let err = edit_extra(&f, agent, Some(args)).unwrap_err();
                assert!(err.to_string().contains("--"));
                f.edit(agent).extra_args = Some(args.into());
            }
        }
        let result = f.get(direct(agent), Terminal, &[], None);
        if agent == "operands" {
            assert_eq!(
                result.unwrap_err(),
                ResolveError::Arguments(ArgumentProblem::Reserved("--".into()))
            );
        } else {
            assert_eq!(result.unwrap().extra_args(), ["--", "hello"]);
        }
    }
}

#[test]
fn field_only_conflicts_name_fields_and_allow_independent_argument_edits() {
    let mut f = Fixture::new();
    let fields = &mut f.edit("operands").driver_fields;
    fields.insert("first_field".into(), StoredValue::plain(PRIVATE));
    fields.insert("second_field".into(), StoredValue::plain(true));
    for extra in [Some("--additional"), None] {
        f.settings = edit_extra(&f, "operands", extra).unwrap().settings;
        assert_eq!(
            f.settings.instances[&id("operands")].extra_args.as_deref(),
            extra
        );
        let err = f.get(direct("operands"), Terminal, &[], None).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("first_field") && message.contains("second_field"),
            "{message}"
        );
        assert!(!message.contains("extra arguments"));
        assert!(!format!("{err:?}{err}").contains(PRIVATE));
    }
}

#[test]
fn field_separators_name_the_field_on_transports_that_refuse_them() {
    let mut f = Fixture::new();
    for (agent, field, transport) in [
        ("robot", "detail", AppSession),
        ("operands", "first_field", Terminal),
    ] {
        f.edit(agent)
            .driver_fields
            .insert(field.into(), StoredValue::plain("--"));
        let err = f.get(direct(agent), transport, &[], None).unwrap_err();
        assert_eq!(err, ResolveError::Field(field.into()));
        assert!(edit_extra(&f, agent, Some("--additional")).is_ok());
    }
}

#[test]
fn builtin_previews_use_the_selected_transport_and_exclude_environment_values() {
    let mut f = Fixture::new();
    for (agent, transport, program, required_arg) in [
        ("claude", AppSession, "claude", Some("--output-format")),
        ("claude", Terminal, "claude", Some("bypassPermissions")),
        ("codex", AppSession, "codex", Some("app-server")),
        (
            "codex",
            Terminal,
            "codex",
            Some("--dangerously-bypass-approvals-and-sandbox"),
        ),
        ("pi", AppSession, "pi", Some("--mode")),
        ("pi", Terminal, "pi", None),
        ("antigravity", AppSession, "agy", Some("acp")),
        (
            "antigravity",
            Terminal,
            "agy",
            Some("--dangerously-skip-permissions"),
        ),
        ("opencode", AppSession, "opencode", Some("acp")),
        ("opencode", Terminal, "opencode", None),
        ("cursor", Terminal, "cursor-agent", Some("--force")),
    ] {
        f.edit(agent).environment =
            vec![NamedValue::new("LOCAL_NAME", StoredValue::plain(PRIVATE))];
        let resolved = f.get(direct(agent), transport, &[], None).unwrap();
        let preview = resolved.preview();
        assert_eq!(preview.program, program);
        if let Some(word) = required_arg {
            assert!(
                preview.args.iter().any(|a| a == word),
                "{agent} {transport:?}"
            );
        } else {
            assert!(preview.args.is_empty());
        }
        assert!(preview.env_keys.iter().any(|k| k == "LOCAL_NAME"));
        assert!(!json!(preview).to_string().contains(PRIVATE));
        assert!(preview.chips.is_empty());
    }
}
