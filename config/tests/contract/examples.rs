//! Every example, built from fixed inputs: the platform, versions, evidence and epoch never
//! depend on where this runs. Paths are only text, so nothing here uses a file or a process.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Instant;

use super::common::TestProfile;
use agent_link::agent::SeparationEvidence;
use agent_link::probe::{ModelList, ModelProbeError, SignInMethod};
use agent_link::program::ProgramError;
use agent_link_config::*;
use serde::Serialize;
use serde_json::{Value, json};

pub const EPOCH: &str = "00112233445566778899aabbccddeeff";
pub const ACCOUNT: &str = "robot_0123456789abcdef";
// An absolute Unix path and, on Windows, a UNC path. The file is never accessed.
pub const MCP_EXECUTABLE: &str = "//fixture/bin/files";
pub const PLATFORM: Platform = Platform::new("fixture-os", "fixture-cpu");

const EVIDENCE: &[SeparationEvidence] = &[
    SeparationEvidence::passed("2.0.0", "fixture-os", "fixture-cpu", "2026-01-01"),
    SeparationEvidence::known_problem("3.0.0", Some("3.0.5")),
];

pub struct Example {
    pub kind: Kind,
    pub text: String,
}

/// What reads a file. The last six are lists of one part of a snapshot, so that each of its
/// variants has an example without a whole snapshot.
#[derive(Clone, Copy)]
pub enum Kind {
    Mutation(&'static str),
    Refresh,
    Snapshot,
    Response,
    Error,
    Accounts,
    Instances,
    Roles,
    Models,
    InstanceErrors,
    Previews,
}

pub fn write(value: &impl Serialize) -> String {
    serde_json::to_string_pretty(value).unwrap() + "\n"
}

pub fn id(id: &str) -> InstanceId {
    InstanceId::new(id).unwrap()
}

fn role(id: &str) -> RoleId {
    RoleId::new(id).unwrap()
}

pub fn host(drivers: DriverRegistry) -> Host {
    let secrets = SecretBackendConfig::OsKeychain {
        service: "example-app".into(),
    };
    host_with(drivers, secrets)
}

/// The secrets are in plain files.
pub fn plaintext_host() -> Host {
    let folder = std::env::temp_dir().join("example-secrets");
    let secrets = SecretBackendConfig::PlaintextFile { folder };
    host_with(DriverRegistry::builtin_on(PLATFORM), secrets)
}

fn host_with(drivers: DriverRegistry, secrets: SecretBackendConfig) -> Host {
    let roles = vec![
        RoleDescriptor::new(
            role("writer"),
            "Writer",
            RoleDefault::Instance(id("claude")),
        )
        .with_description("Writes drafts"),
        RoleDescriptor::new(
            role("reviewer"),
            "Reviewer",
            RoleDefault::FollowRole(role("writer")),
        ),
    ];
    // Never in a snapshot. It only has to be absolute on this platform.
    let accounts = std::env::temp_dir().join("example-accounts");
    Host::new(HostConfig::new(roles, accounts, secrets), drivers).unwrap()
}

pub fn builtin_host() -> Host {
    host(DriverRegistry::builtin_on(PLATFORM))
}

/// Also has `robot`, which can have extra accounts, and has every kind of field.
pub fn robot_host() -> Host {
    let mut drivers = DriverRegistry::builtin_on(PLATFORM);
    let argument = |name: &str| FieldTarget::argument(name);
    let robot = TestProfile {
        config_dir: Some("ROBOT_HOME"),
        evidence: EVIDENCE,
        listed_efforts: &["brisk", "deep"],
        refused: &["--managed"],
        private_arg_error: Some("--private"),
        ..TestProfile::full("robot")
    };
    let robot = robot
        .driver()
        .with_field(FieldDescriptor::text(
            "note",
            "Note",
            FieldTarget::environment("ROBOT_NOTE"),
        ))
        .with_field(
            FieldDescriptor::integer("limit", "Limit", argument("--limit"), 1, 9)
                .with_description("From 1 to 9")
                .with_placeholder("e.g. 5")
                .reserving_env(["ROBOT_LIMIT"]),
        )
        .with_field(FieldDescriptor::password(
            "token",
            "Token",
            FieldTarget::environment("ROBOT_TOKEN"),
        ))
        .with_field(
            FieldDescriptor::select(
                "region",
                "Region",
                argument("--region"),
                [
                    SelectOption::new("eu", "Europe"),
                    SelectOption::new("us", "United States"),
                ],
            )
            .with_default("eu")
            .visible_when("fast", [true])
            .routing(),
        )
        .with_field(FieldDescriptor::switch("fast", "Fast", argument("--fast")));
    drivers.register(robot).unwrap();
    host(drivers)
}

/// Also has `split`, whose terminal refuses a model that its app session accepts. Its
/// default model has its own name.
pub fn split_host() -> Host {
    let mut drivers = DriverRegistry::builtin_on(PLATFORM);
    let split = TestProfile {
        terminal_refused_model: Some("app-only"),
        default_model_alias: Some("plain"),
        ..TestProfile::full("split")
    };
    drivers.register(split.driver()).unwrap();
    host(drivers)
}

pub fn publisher() -> SnapshotPublisher {
    SnapshotPublisher::with_epoch(EPOCH)
}

pub fn snapshot(host: &Host, observed: ObservedSettings) -> AgentSettingsSnapshot {
    let read = || Ok::<_, Infallible>(observed);
    publisher().publish(host, read).unwrap()
}

pub fn ready(settings: AgentSettings) -> ObservedSettings {
    ObservedSettings::new(
        LoadedSettings::Ready {
            revision: 3,
            settings,
            added: Default::default(),
        },
        true,
    )
}

pub fn secret(id: &str) -> StoredValue {
    StoredValue::Secret {
        reference: SecretRef {
            id: SecretId::new(id).unwrap(),
            backend: SecretBackendKind::OsKeychain,
            store: None,
        },
    }
}

/// A finished check that found a working program.
pub fn evidence(version: &str) -> CheckEvidence {
    CheckEvidence {
        program: ProgramState::Available,
        executable: Some("/fixture/bin/agent".into()),
        signed_in: Some(true),
        cli_version: Some(version.into()),
        program_key: Some("private-key".into()),
        ..Default::default()
    }
}

pub fn checked(result: Result<CheckEvidence, CheckFailure>) -> ObservedInstance {
    ObservedInstance {
        status: Some(CheckedStatus {
            checked_at: Instant::now(),
            result,
            model_fingerprint: Some("current".into()),
            launch_block: None,
            folder_problem: None,
        }),
        ..Default::default()
    }
}

/// A check whose result also stops launches.
pub fn blocked(
    result: Result<CheckEvidence, CheckFailure>,
    block: CheckFailure,
    folder: Option<FolderProblem>,
) -> ObservedInstance {
    let mut observed = checked(result);
    let status = observed.status.as_mut().unwrap();
    status.launch_block = Some(block);
    status.folder_problem = folder;
    observed
}

pub fn models(result: Result<Value, ModelProbeError>) -> StoredModelCache {
    StoredModelCache {
        fingerprint: "current".into(),
        revision: 3,
        result: result.map(|list| serde_json::from_value::<ModelList>(list).unwrap()),
    }
}

pub fn listed() -> Value {
    json!({
        "source": "cli",
        "models": [
            { "id": "default", "label": "Default", "is_default": true },
            {
                "id": "swift", "label": "Swift", "efforts": ["low", "high"],
                "default_effort": "low",
            },
            { "id": "plain", "efforts": [] },
        ],
    })
}

/// The settings of one extra `robot` account.
pub fn account() -> AgentInstanceConfig {
    let mut account = AgentInstanceConfig::new("robot");
    account.config_dir = Some(format!("/fixture/accounts/{ACCOUNT}"));
    account
}

/// One `robot` account with this check, next to the built-in instances.
pub fn account_row(account: AgentInstanceConfig, observed: ObservedInstance) -> InstanceSnapshot {
    let host = robot_host();
    let mut settings = AgentSettings::new(host.drivers());
    settings.instances.insert(id(ACCOUNT), account);
    let observed = ready(settings).with_instance(id(ACCOUNT), observed);
    row(snapshot(&host, observed), ACCOUNT)
}

/// The built-in `robot` instance, after `edit`, with this check.
pub fn robot_row(
    edit: impl FnOnce(&mut AgentInstanceConfig),
    observed: ObservedInstance,
) -> InstanceSnapshot {
    let host = robot_host();
    let mut settings = AgentSettings::new(host.drivers());
    edit(settings.instances.get_mut(&id("robot")).unwrap());
    let observed = ready(settings).with_instance(id("robot"), observed);
    row(snapshot(&host, observed), "robot")
}

pub fn settings_of(snapshot: AgentSettingsSnapshot) -> ReadySnapshot {
    match snapshot {
        AgentSettingsSnapshot::Ready(ready) => *ready,
        AgentSettingsSnapshot::Locked(_) => panic!("the settings are locked"),
    }
}

pub fn row(snapshot: AgentSettingsSnapshot, instance: &str) -> InstanceSnapshot {
    let mut rows = settings_of(snapshot).instances.into_iter();
    rows.find(|row| row.id.as_str() == instance).unwrap()
}

pub fn choice(model: &str, effort: Option<&str>) -> Option<ModelChoice> {
    Some(ModelChoice {
        model: model.into(),
        effort: effort.map(Into::into),
    })
}

/// All six agents, each working, with the settings that a user can change.
fn healthy() -> AgentSettingsSnapshot {
    let host = builtin_host();
    let mut settings = AgentSettings::new(host.drivers());
    let claude = settings.instances.get_mut(&id("claude")).unwrap();
    claude.display_name = Some("Main Claude".into());
    claude.accent_color = Some("#336699".into());
    claude.model_choice = choice("swift", Some("high"));
    claude.custom_models = vec!["my-model".into()];
    claude.extra_args = Some("--add-dir /fixture/shared".into());
    claude.environment = vec![
        NamedValue::new("EXAMPLE_REGION", StoredValue::plain("eu")),
        NamedValue::new("EXAMPLE_TOKEN", secret("example-token")),
    ];
    claude.driver_fields = [("auto_compact_window".into(), StoredValue::plain("300000"))].into();
    settings
        .instances
        .get_mut(&id("cursor"))
        .unwrap()
        .driver_fields = [("api_key".into(), secret("cursor-key"))].into();
    settings.mcp_servers = [
        (
            McpServerId::new("files").unwrap(),
            McpServerConfig {
                display_name: "Files".into(),
                enabled: true,
                transport: McpTransport::Stdio {
                    executable: MCP_EXECUTABLE.into(),
                    args: vec!["--read-only".into()],
                    environment: vec![NamedValue::new("FILES_TOKEN", secret("files-token"))],
                },
            },
        ),
        (
            McpServerId::new("search").unwrap(),
            McpServerConfig {
                display_name: "Search".into(),
                enabled: false,
                transport: McpTransport::Http {
                    url: "https://search.example/mcp".into(),
                    headers: vec![NamedValue::new("X-Region", StoredValue::plain("eu"))],
                },
            },
        ),
    ]
    .into();
    let codex = settings.instances.get_mut(&id("codex")).unwrap();
    codex
        .disabled_mcp_servers
        .insert(McpServerId::new("search").unwrap());
    let mut observed = ready(settings);
    for (instance, version, method) in [
        ("claude", "2.1.332", SignInMethod::ClaudeAi),
        ("codex", "0.172.0", SignInMethod::ChatGpt),
        ("opencode", "2.4.2", SignInMethod::Unknown),
        ("pi", "1.7.0", SignInMethod::Unknown),
        ("antigravity", "1.5.20", SignInMethod::Unknown),
        ("cursor", "2026.11.13", SignInMethod::Unknown),
    ] {
        let is_known = method != SignInMethod::Unknown;
        let mut check = checked(Ok(CheckEvidence {
            executable: Some(format!("/fixture/bin/{instance}").into()),
            signed_in: is_known.then_some(true),
            method,
            ..evidence(version)
        }));
        check.models = Some(models(Ok(if is_known {
            listed()
        } else {
            json!({ "source": "fallback", "models": [] })
        })));
        observed = observed.with_instance(id(instance), check);
    }
    snapshot(&host, observed)
}

/// The operator chose another store, but one secret is still in the first one.
fn plaintext_store() -> AgentSettingsSnapshot {
    let host = plaintext_host();
    let mut settings = AgentSettings::new(host.drivers());
    let claude = settings.instances.get_mut(&id("claude")).unwrap();
    claude.environment = vec![NamedValue::new("EXAMPLE_TOKEN", secret("example-token"))];
    let observed = ready(settings).with_instance(id("claude"), checked(Ok(evidence("2.1.332"))));
    snapshot(&host, observed)
}

/// Every snapshot, by its file's name. Each shows one main case.
fn snapshots() -> Vec<(&'static str, AgentSettingsSnapshot)> {
    let robot = |edit: fn(&mut AgentSettings), checks: Vec<(&str, ObservedInstance)>| {
        let host = robot_host();
        let mut settings = AgentSettings::new(host.drivers());
        edit(&mut settings);
        let observed = checks
            .into_iter()
            .fold(ready(settings), |all, (name, check)| {
                all.with_instance(id(name), check)
            });
        snapshot(&host, observed)
    };
    let add_account = |settings: &mut AgentSettings| {
        settings.instances.insert(id(ACCOUNT), account());
    };
    let locked = |reason| {
        let locked = LockedSettings {
            schema_version: Some(3),
            revision: 3,
            reason,
        };
        let observed = ObservedSettings::new(LoadedSettings::Locked(locked), true);
        snapshot(&builtin_host(), observed)
    };
    vec![
        ("healthy", healthy()),
        ("plaintext_store", plaintext_store()),
        (
            "checking",
            robot(
                |_| {},
                vec![(
                    "robot",
                    ObservedInstance {
                        checking: true,
                        looking_up: true,
                        ..Default::default()
                    },
                )],
            ),
        ),
        (
            "warning",
            robot(
                add_account,
                vec![
                    (
                        "robot",
                        checked(Ok(CheckEvidence {
                            signed_in: Some(false),
                            ..evidence("2.0.0")
                        })),
                    ),
                    (ACCOUNT, checked(Ok(evidence("2.1.0")))),
                ],
            ),
        ),
        (
            "error",
            robot(
                |settings| {
                    let robot = settings.instances.get_mut(&id("robot")).unwrap();
                    robot.driver_fields =
                        [("token".into(), StoredValue::plain("never-shown"))].into();
                },
                vec![("robot", checked(Err(CheckFailure::Settings)))],
            ),
        ),
        (
            "shared_folder",
            robot(
                add_account,
                vec![
                    ("robot", checked(Ok(evidence("2.0.0")))),
                    (
                        ACCOUNT,
                        blocked(
                            Err(CheckFailure::MissingFolder),
                            CheckFailure::MissingFolder,
                            Some(FolderProblem::Shared),
                        ),
                    ),
                ],
            ),
        ),
        (
            "disabled",
            robot(
                |settings| {
                    settings.instances.get_mut(&id("robot")).unwrap().enabled = false;
                },
                vec![],
            ),
        ),
        (
            "missing",
            robot(
                |_| {},
                vec![(
                    "robot",
                    blocked(
                        Ok(CheckEvidence {
                            program: ProgramState::Missing,
                            lookup_error: Some(ProgramError::NotFound),
                            ..Default::default()
                        }),
                        CheckFailure::MissingProgram,
                        None,
                    ),
                )],
            ),
        ),
        (
            "unavailable",
            robot(
                |settings| {
                    let mut gone = AgentInstanceConfig::new("retired");
                    gone.driver_fields =
                        [("anything".into(), StoredValue::plain("kept-value"))].into();
                    settings.instances.insert(id("retired"), gone);
                },
                vec![],
            ),
        ),
        ("locked_invalid_json", locked(LockReason::InvalidJson)),
        ("locked_invalid", locked(LockReason::Invalid)),
        ("locked_newer_schema", locked(LockReason::NewerSchema)),
    ]
}

/// The exact JSON of each change. `SettingsMutation` can't be written, because it can hold
/// secrets. The kinds repeat when a change has more than one form.
fn mutations() -> Vec<(&'static str, &'static str, Value)> {
    let simple = |kind: &'static str, value: Value| {
        let form = json!({ "type": kind, "instance_id": "claude", "value": value });
        (kind, kind, form)
    };
    let env = |secret: bool, value: Value| {
        json!({
            "type": "set_instance_env", "instance_id": "claude", "name": "EXAMPLE_TOKEN",
            "new_name": null, "secret": secret, "value": value,
        })
    };
    let server = |server_id: Value, transport: Value| {
        json!({
            "type": "upsert_mcp_server", "server_id": server_id, "display_name": "Files",
            "enabled": true, "transport": transport,
        })
    };
    vec![
        (
            "assign_role",
            "assign_role",
            json!({ "type": "assign_role", "role_id": "writer", "instance_id": "codex" }),
        ),
        (
            "assign_role_default",
            "assign_role",
            json!({ "type": "assign_role", "role_id": "writer", "instance_id": null }),
        ),
        (
            "set_instance_enabled",
            "set_instance_enabled",
            json!({ "type": "set_instance_enabled", "instance_id": "pi", "enabled": false }),
        ),
        (
            "create_instance",
            "create_instance",
            json!({
                "type": "create_instance", "driver_id": "robot", "display_name": "Second",
                "accent_color": "#336699",
            }),
        ),
        (
            "remove_instance",
            "remove_instance",
            json!({ "type": "remove_instance", "instance_id": ACCOUNT }),
        ),
        (
            "reset_instance",
            "reset_instance",
            json!({ "type": "reset_instance", "instance_id": "claude" }),
        ),
        simple("set_instance_display_name", json!("Main Claude")),
        simple("set_instance_accent_color", Value::Null),
        simple("set_instance_program", json!("/fixture/bin/claude")),
        simple("set_instance_config_dir", json!("~/claude-work")),
        simple("set_instance_extra_args", json!("--verbose")),
        simple("set_instance_credential_inheritance", json!(false)),
        simple(
            "set_instance_model_choice",
            json!({ "model": "swift", "effort": "high" }),
        ),
        (
            "add_custom_model",
            "add_custom_model",
            json!({ "type": "add_custom_model", "instance_id": "claude", "model": "my-model" }),
        ),
        (
            "remove_custom_model",
            "remove_custom_model",
            json!({ "type": "remove_custom_model", "instance_id": "claude", "model": "my-model" }),
        ),
        (
            "set_instance_env",
            "set_instance_env",
            env(true, json!({ "op": "set", "value": "example-value" })),
        ),
        (
            "set_instance_env_keep",
            "set_instance_env",
            env(true, json!({ "op": "keep" })),
        ),
        (
            "remove_instance_env",
            "remove_instance_env",
            json!({
                "type": "remove_instance_env", "instance_id": "claude",
                "name": "EXAMPLE_TOKEN",
            }),
        ),
        (
            "set_instance_driver_field",
            "set_instance_driver_field",
            json!({
                "type": "set_instance_driver_field", "instance_id": "claude",
                "key": "auto_compact_window", "value": { "op": "set", "value": "300000" },
            }),
        ),
        (
            "clear_instance_driver_field",
            "clear_instance_driver_field",
            json!({
                "type": "clear_instance_driver_field", "instance_id": "claude",
                "key": "auto_compact_window",
            }),
        ),
        (
            "upsert_mcp_server_stdio",
            "upsert_mcp_server",
            server(
                json!("files"),
                json!({
                    "type": "stdio", "executable": "/fixture/bin/files", "args": ["--read-only"],
                    "environment": [{
                        "name": "FILES_TOKEN", "previous_name": "OLD_TOKEN", "secret": true,
                        "value": { "op": "keep" },
                    }],
                }),
            ),
        ),
        (
            "upsert_mcp_server_http",
            "upsert_mcp_server",
            server(
                Value::Null,
                json!({
                    "type": "http", "url": "https://files.example/mcp",
                    "headers": [{
                        "name": "X-Region", "previous_name": null, "secret": false,
                        "value": { "op": "set", "value": "eu" },
                    }],
                }),
            ),
        ),
        (
            "remove_mcp_server",
            "remove_mcp_server",
            json!({ "type": "remove_mcp_server", "server_id": "files" }),
        ),
        (
            "set_instance_mcp_enabled",
            "set_instance_mcp_enabled",
            json!({
                "type": "set_instance_mcp_enabled", "instance_id": "codex",
                "server_id": "files", "enabled": false,
            }),
        ),
    ]
}

fn responses() -> Vec<(&'static str, MutationResponse)> {
    let host = robot_host();
    let response = |edit: fn(&mut AgentSettings), created: Option<&str>, kept: &[&str]| {
        let mut settings = AgentSettings::new(host.drivers());
        edit(&mut settings);
        let kept = kept.iter().map(ToString::to_string).collect();
        let snapshot = snapshot(&host, ready(settings));
        MutationResponse::new(snapshot, created.map(id), kept)
    };
    let add = |settings: &mut AgentSettings| {
        settings.instances.insert(id(ACCOUNT), account());
    };
    // Nothing returns this one until MCP is added.
    fn new_server() -> McpServerId {
        McpServerId::new("mcp_0123456789abcdef").unwrap()
    }
    let add_server = |settings: &mut AgentSettings| {
        let server = McpServerConfig {
            display_name: "Files".into(),
            enabled: true,
            transport: McpTransport::Http {
                url: "https://files.example/mcp".into(),
                headers: vec![NamedValue::new("X-Region", StoredValue::plain("eu"))],
            },
        };
        settings.mcp_servers.insert(new_server(), server);
    };
    let mut server = response(add_server, None, &[]);
    server.created_mcp_server_id = Some(new_server());
    vec![
        ("created_mcp_server", server),
        ("changed", response(|_| {}, None, &[])),
        ("created", response(add, Some(ACCOUNT), &[])),
        (
            "removed",
            response(
                |_| {},
                None,
                &[
                    "/fixture/chosen",
                    "/fixture/accounts/robot_0123456789abcdef",
                ],
            ),
        ),
    ]
}

fn errors() -> Vec<AgentSettingsError> {
    use ErrorCode as Code;
    let simple = |code, message: &str| AgentSettingsError::new(code, message);
    let of = |error: MutationError| AgentSettingsError::from_mutation(&error).unwrap();
    vec![
        of(MutationError::Rejected {
            place: SettingsPlace::Instance {
                id: id("claude"),
                field: "extra_args",
            },
            problem: ArgumentProblem::Quoting.into(),
        }),
        simple(Code::Unauthorized, "sign in to continue"),
        simple(Code::Forbidden, "this address isn't allowed"),
        of(MutationError::NotFound(MissingItem::Instance)),
        of(MutationError::Conflict {
            current_revision: 4,
        }),
        of(MutationError::Locked(LockedSettings {
            schema_version: Some(3),
            revision: 3,
            reason: LockReason::NewerSchema,
        })),
        simple(
            Code::ConversationReadOnly,
            "this conversation's original setup is unavailable",
        ),
        of(MutationError::AccountBlocked(AccountBlock::TooOld)),
        simple(Code::RateLimited, "too many failed sign-in attempts"),
        of(MutationError::SecretStoreUnavailable),
        of(MutationError::Repository(RepositoryError::Unavailable)),
    ]
}

/// One account for each reason that it can be blocked, then every other decision.
fn accounts() -> Vec<AccountSnapshot> {
    let version = |version: Option<&str>, block: Option<AccountBlock>| {
        let found = CheckEvidence {
            cli_version: version.map(Into::into),
            blocked: block,
            signed_in: None,
            ..evidence("")
        };
        match block {
            Some(block) => blocked(Ok(found), CheckFailure::Account(block), None),
            None => checked(Ok(found)),
        }
    };
    let folder = |problem| {
        let failure = CheckFailure::MissingFolder;
        account_row(account(), blocked(Err(failure), failure, problem))
    };
    let mut no_evidence = AgentInstanceConfig::new("claude");
    no_evidence.config_dir = Some("/fixture/accounts/claude_0123456789abcdef".into());
    let host = robot_host();
    let mut settings = AgentSettings::new(host.drivers());
    let claude = id("claude_0123456789abcdef");
    settings.instances.insert(claude.clone(), no_evidence);
    let rows = [
        row(snapshot(&host, ready(settings)), claude.as_str()),
        account_row(
            account(),
            version(None, Some(AccountBlock::UnreadableVersion)),
        ),
        account_row(
            account(),
            version(Some("1.9.0"), Some(AccountBlock::TooOld)),
        ),
        account_row(
            account(),
            version(Some("3.0.1"), Some(AccountBlock::KnownProblem)),
        ),
        folder(Some(FolderProblem::Missing)),
        folder(Some(FolderProblem::Link)),
        folder(Some(FolderProblem::Shared)),
        folder(Some(FolderProblem::SharedLogin)),
        folder(None),
        account_row(account(), ObservedInstance::default()),
        account_row(account(), version(Some("2.0.0"), None)),
        account_row(account(), version(Some("2.5.0"), None)),
    ];
    rows.into_iter().map(|row| row.account.unwrap()).collect()
}

/// Saved settings that break each of the driver's rules.
fn problems() -> Vec<InstanceSnapshot> {
    let host = robot_host();
    let mut settings = AgentSettings::new(host.drivers());
    let robot = settings.instances.get_mut(&id("robot")).unwrap();
    robot.environment = vec![NamedValue::new("ROBOT_HOME", StoredValue::plain("eu"))];
    robot.driver_fields = [
        ("limit".into(), StoredValue::plain("100")),
        ("note".into(), secret("robot-note")),
        ("token".into(), StoredValue::plain("never-shown")),
    ]
    .into();
    let antigravity = settings.instances.get_mut(&id("antigravity")).unwrap();
    antigravity.config_dir = Some("/fixture/antigravity".into());
    let snapshot = snapshot(&host, ready(settings));
    vec![row(snapshot.clone(), "robot"), row(snapshot, "antigravity")]
}

fn roles() -> Vec<RoleSnapshot> {
    let host = robot_host();
    let writer = |instance: &str| {
        let mut settings = AgentSettings::new(host.drivers());
        let retired = AgentInstanceConfig::new("retired");
        settings.instances.insert(id("retired"), retired);
        settings.instances.get_mut(&id("pi")).unwrap().enabled = false;
        settings.roles.insert(role("writer"), id(instance));
        settings_of(snapshot(&host, ready(settings))).roles
    };
    // Only the first has both roles, to show a role that follows another one.
    let mut all = writer("robot");
    for instance in ["cursor", "pi", "retired", "gone"] {
        all.push(writer(instance).remove(0));
    }
    all
}

/// Every lookup error in `agent-link`, by its name in JSON.
pub const LOOKUP_ERRORS: [&str; 16] = [
    "program_missing",
    "program_lookup_failed",
    "invalid_environment",
    "invalid_command",
    "folder_unavailable",
    "start_failed",
    "timed_out",
    "failed",
    "refused",
    "no_models",
    "unreadable",
    "output_too_large",
    "too_many_models",
    "too_many_pages",
    "repeated_cursor",
    "profile_panicked",
];

fn model_results() -> Vec<ModelsSnapshot> {
    let result = |edit: &dyn Fn(&mut ObservedInstance)| {
        let mut observed = checked(Ok(evidence("2.0.0")));
        edit(&mut observed);
        robot_row(|_| {}, observed).models
    };
    let mut all = vec![
        result(&|_| {}),
        result(&|it| it.looking_up = true),
        result(&|it| it.models = Some(models(Ok(listed())))),
        result(&|it| {
            let none = json!({ "source": "fallback", "models": [] });
            it.models = Some(models(Ok(none)));
        }),
        result(&|it| it.model_error = Some(CheckFailure::Cache)),
        result(&|it| it.model_error = Some(CheckFailure::Worker)),
    ];
    all.extend(LOOKUP_ERRORS.map(|name| {
        let error: ModelProbeError = serde_json::from_value(json!(name)).unwrap();
        result(&|it| it.models = Some(models(Err(error))))
    }));
    all
}

fn instance_errors() -> Vec<InstanceErrorSnapshot> {
    let wrong_store = SecretError::WrongBackend(SecretBackendKind::PlaintextFile);
    let program = |program, lookup_error| {
        Ok(CheckEvidence {
            program,
            lookup_error,
            ..Default::default()
        })
    };
    let mut all: Vec<_> = [
        checked(Err(CheckFailure::Settings)),
        checked(Err(CheckFailure::Secret(SecretError::Unavailable))),
        checked(Err(CheckFailure::Secret(SecretError::Missing))),
        checked(Err(CheckFailure::Secret(wrong_store))),
        blocked(
            program(ProgramState::Missing, Some(ProgramError::NotFound)),
            CheckFailure::MissingProgram,
            None,
        ),
        blocked(
            program(ProgramState::CannotStart, None),
            CheckFailure::CannotStart,
            None,
        ),
        checked(program(
            ProgramState::LookupFailed,
            Some(ProgramError::TildeInPath),
        )),
        checked(program(ProgramState::Unknown, None)),
        blocked(Ok(evidence("2.0.0")), CheckFailure::SignedOut, None),
        checked(Err(CheckFailure::Worker)),
    ]
    .into_iter()
    .flat_map(|observed| robot_row(|_| {}, observed).errors)
    .collect();
    // Nothing makes this one until MCP is added.
    let servers = ["files", "search"].map(|id| McpServerId::new(id).unwrap());
    all.push(InstanceErrorSnapshot::mcp_conflict(servers));
    all
}

fn previews() -> Vec<PreviewSnapshot> {
    let preview = |edit: &dyn Fn(&mut AgentInstanceConfig)| {
        let mut row = robot_row(edit, ObservedInstance::default());
        row.previews.remove(&TransportKind::AppSession).unwrap()
    };
    let set = |key: &str, value: &str| {
        let field = (key.to_owned(), StoredValue::plain(value));
        move |it: &mut AgentInstanceConfig| it.driver_fields = [field.clone()].into()
    };
    let variable = |name: &'static str| {
        move |it: &mut AgentInstanceConfig| {
            it.environment = vec![NamedValue::new(name, StoredValue::plain("1"))];
        }
    };
    let effort = |it: &mut AgentInstanceConfig| {
        it.model_choice = choice("swift", Some("extreme"));
    };
    vec![
        preview(&|it| {
            it.model_choice = choice("swift", Some("deep"));
            it.extra_args = Some("--never-shown".into());
            it.environment = vec![NamedValue::new(
                "SHOWN_NAME",
                StoredValue::plain("never-shown"),
            )];
        }),
        preview(&set("token", "never-shown")),
        preview(&variable("SECONDS")),
        preview(&|it| it.model_choice = choice("--not-a-model", None)),
        preview(&effort),
        preview(&|it| it.extra_args = Some("--managed".into())),
        preview(&|it| {
            it.driver_fields = [("region".into(), StoredValue::plain("eu"))].into();
            it.extra_args = Some("--region us".into());
        }),
        PreviewSnapshot::error(PreviewErrorCode::DriverField),
        PreviewSnapshot::error(PreviewErrorCode::Profile),
        PreviewSnapshot::error(PreviewErrorCode::Unavailable),
    ]
}

/// Every example, by its path in the fixture folder.
pub fn examples() -> BTreeMap<String, Example> {
    let mut all = BTreeMap::new();
    let mut add = |name: String, kind, text| {
        let example = Example { kind, text };
        assert!(all.insert(name.clone(), example).is_none(), "{name}");
    };
    for (name, kind, mutation) in mutations() {
        let request = json!({ "expected_revision": 3, "mutation": mutation });
        add(
            format!("requests/mutations/{name}.json"),
            Kind::Mutation(kind),
            write(&request),
        );
    }
    for (name, request) in [
        ("refresh_all", json!({})),
        ("refresh_instance", json!({ "instance_id": "claude" })),
    ] {
        add(
            format!("requests/{name}.json"),
            Kind::Refresh,
            write(&request),
        );
    }
    for (name, snapshot) in snapshots() {
        add(
            format!("snapshots/{name}.json"),
            Kind::Snapshot,
            write(&snapshot),
        );
    }
    for (name, response) in responses() {
        add(
            format!("responses/{name}.json"),
            Kind::Response,
            write(&response),
        );
    }
    for error in errors() {
        let code = super::coverage::error_code(error.code);
        add(format!("errors/{code}.json"), Kind::Error, write(&error));
    }
    for (name, kind, text) in [
        ("accounts", Kind::Accounts, write(&accounts())),
        ("driver_problems", Kind::Instances, write(&problems())),
        ("roles", Kind::Roles, write(&roles())),
        ("models", Kind::Models, write(&model_results())),
        (
            "instance_errors",
            Kind::InstanceErrors,
            write(&instance_errors()),
        ),
        ("previews", Kind::Previews, write(&previews())),
    ] {
        add(format!("parts/{name}.json"), kind, text);
    }
    all
}
