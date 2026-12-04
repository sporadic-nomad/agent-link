//! Exact launch contracts, using isolated programs and homes.
mod common;
#[cfg(unix)]
use agent_link_config::*;
#[cfg(unix)]
use common::TestProfile;

#[cfg(unix)]
#[path = "materialize/shared_login.rs"]
mod shared_login;

#[cfg(unix)]
#[path = "materialize/mcp.rs"]
mod mcp;

#[cfg(unix)]
mod launches {
    use super::*;
    use agent_link::env::EnvPolicy;
    use agent_link::{PtySize, SpawnMode};
    use common::{repository::MemoryRepository, secret_store::MemorySecrets};
    use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc};
    pub(crate) const SIZE: PtySize = PtySize { rows: 24, cols: 80 };
    const EVIDENCE: &[agent_link::agent::SeparationEvidence] =
        &[agent_link::agent::SeparationEvidence::passed(
            "2.0.0",
            "fixture",
            "cpu",
            "2026-01-01",
        )];
    pub(crate) const EXTRA: &str = "robot_0123456789abcdef";

    fn executable(file: &Path, script: &str) {
        fs::write(file, script).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    }

    pub(crate) struct Fixture {
        pub(crate) root: tempfile::TempDir,
        pub(crate) store: SettingsStore,
        pub(crate) settings: AgentSettings,
        pub(crate) secrets: Arc<MemorySecrets>,
        pub(crate) context: LaunchContext,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            Self::with_robot(TestProfile::driver)
        }

        /// `driver` makes `robot`'s driver from its usual profile.
        pub(crate) fn with_robot(driver: impl FnOnce(TestProfile) -> Driver) -> Self {
            let root = tempfile::tempdir().unwrap();
            let cwd = root.path();
            let mut drivers = DriverRegistry::builtin_on(Platform::new("fixture", "cpu"));
            let robot = TestProfile {
                show_launcher_arg: true,
                leave_trust_copy: true,
                login_check: Some(agent_link::agent::LoginCheck {
                    args: &["status"],
                    signed_out_marker: "no login",
                }),
                keys: &["API_KEY"],
                routing: &["ROUTE"],
                login_storage: &["LOGIN_STORE", "CLAUDE_SECURESTORAGE_CONFIG_DIR"],
                config_dir: Some("ROBOT_HOME"),
                default_config_dir: Some(".robot"),
                shared_logins: &[".shared/login", ".second-login"],
                sign_in: Some(agent_link::agent::SignInCommand::Fixed(&["login"])),
                evidence: EVIDENCE,
                ..TestProfile::full("robot")
            };
            drivers
                .register(driver(robot).with_version_line("robot ", ""))
                .unwrap();
            let host = Host::new(
                HostConfig::new(
                    vec![],
                    cwd.join("accounts"),
                    SecretBackendConfig::OsKeychain {
                        service: "fixture".into(),
                    },
                ),
                drivers,
            )
            .unwrap();
            let mut settings = AgentSettings::new(host.drivers());
            let mut extra = AgentInstanceConfig::new("robot");
            fs::create_dir(cwd.join("account")).unwrap();
            extra.config_dir = Some(format!("{}/account/./", cwd.display()));
            settings
                .instances
                .insert(InstanceId::new(EXTRA).unwrap(), extra);
            for instance in settings.instances.values_mut() {
                instance.program = Some("fixture-agent".into());
            }
            executable(
                &cwd.join("fixture-agent"),
                r#"#!/bin/sh
{
printf '%s\0' "$0" "$#" "$@"
/usr/bin/env -0
printf '\0'
} >> "$CAPTURE"
case "$1" in --version) [ -z "$AFTER_VERSION" ] || /bin/sh "$AFTER_VERSION"; echo "${VERSION_LINE:-robot 2.0.0}";; esac
"#,
            );
            // The same startup file runs during lookup and RPC. Direct PTYs use only its PATH.
            executable(
                &cwd.join("shell"),
                r#"#!/bin/sh
echo run >> "$HOME/shell-starts"
. "$HOME/startup"
exec /bin/sh -c "$4"
"#,
            );
            fs::write(cwd.join("startup"), r#"export PATH="$HOME" API_KEY=shell-key ROUTE=shell-route LOGIN_STORE=shell-login ROBOT_HOME=/unused/startup STARTUP=yes
"#).unwrap();
            let mut context = LaunchContext::new(cwd);
            context.shell = Some(cwd.join("shell").to_str().unwrap().into());
            context.env = EnvPolicy {
                inherit: false,
                ..EnvPolicy::default()
            };
            context
                .env
                .set("HOME", cwd)
                .set("CAPTURE", cwd.join("capture"));
            let secrets = Arc::new(MemorySecrets::default());
            let store = SettingsStore::new(host, MemoryRepository::empty())
                .with_secret_store(secrets.clone(), Arc::new(SystemSecretClock));
            Self {
                root,
                store,
                settings,
                secrets,
                context,
            }
        }
        fn edit(&mut self, id: &str) -> &mut AgentInstanceConfig {
            self.settings
                .instances
                .get_mut(&InstanceId::new(id).unwrap())
                .unwrap()
        }
        /// As after a status check of the fixture's program that read `version`.
        pub(crate) fn resolve(
            &self,
            id: &str,
            transport: Transport,
            version: &str,
        ) -> ResolvedLaunch {
            let program = ProgramIdentity::of(&self.root.path().join("fixture-agent"));
            self.resolve_checked(id, transport, version, program)
        }
        fn resolve_checked(
            &self,
            id: &str,
            transport: Transport,
            version: &str,
            checked_program: Option<ProgramIdentity>,
        ) -> ResolvedLaunch {
            let id = InstanceId::new(id).unwrap();
            let status = BTreeMap::from([(
                id.clone(),
                LaunchStatus {
                    cli_version: Some(version.into()),
                    checked_program,
                    ..Default::default()
                },
            )]);
            resolve(
                self.store.host(),
                &self.settings,
                LaunchTarget::Instance(id),
                transport,
                Default::default(),
                &status,
            )
            .unwrap()
        }
    }

    #[test]
    fn folders_and_version_admission_precede_secret_reads() {
        let mut f = Fixture::new();
        f.edit(EXTRA).environment.push(NamedValue::new(
            "TOKEN",
            StoredValue::Secret {
                reference: SecretRef {
                    backend: SecretBackendKind::OsKeychain,
                    id: SecretId::new("s_00000000000000000000000000000000").unwrap(),
                    store: None,
                },
            },
        ));
        let blocked = f.resolve(EXTRA, Transport::Terminal, "1.0.0");
        let make = |action| f.store.materialize(&blocked, action, &f.context);
        assert!(matches!(
            make(LaunchAction::Terminal(TerminalTrust::AnswerAll, SIZE)),
            Err(MaterializeError::Account(AccountBlock::TooOld))
        ));
        assert!(matches!(
            make(LaunchAction::Version),
            Err(MaterializeError::Secret(SecretError::Missing))
        ));
        let order = std::sync::atomic::Ordering::SeqCst;
        let reads = f.secrets.reads.load(order);
        assert!(matches!(
            make(LaunchAction::FindProgram),
            Ok(MaterializedLaunch::Program(_))
        ));
        assert_eq!(f.secrets.reads.load(order), reads);
        fs::remove_dir(f.root.path().join("account")).unwrap();
        assert!(matches!(
            make(LaunchAction::Version),
            Err(MaterializeError::MissingFolder)
        ));
        assert!(!f.root.path().join("capture").exists());
    }

    #[test]
    fn sign_in_is_only_the_driver_command_on_the_exact_program() {
        let mut f = Fixture::new();
        for (driver, provider, expected) in [
            ("claude", None, vec!["auth", "login"]),
            ("codex", None, vec!["login"]),
            ("opencode", None, vec!["auth", "login"]),
            ("pi", Some("provider"), vec!["auth", "login", "provider"]),
            ("antigravity", None, vec!["acp", "--login"]),
            ("cursor", None, vec!["login"]),
        ] {
            let resolved = f.resolve(driver, Transport::Terminal, "1.0.0");
            f.edit(driver).program = Some("different-program".into());
            let launch = f
                .store
                .materialize(&resolved, LaunchAction::SignIn(provider, SIZE), &f.context)
                .unwrap();
            let MaterializedLaunch::SignIn(spec) = launch else {
                panic!()
            };
            let SpawnMode::Direct { program, args } = spec.mode else {
                panic!()
            };
            assert_eq!(program, f.root.path().join("fixture-agent"));
            assert_eq!(args, expected);
            assert_eq!(spec.env.configured_path(), Some(f.root.path().as_os_str()));
        }
    }
    const WAIT: std::time::Duration = std::time::Duration::from_secs(8);

    fn wait_pty(mut next: impl FnMut() -> agent_link::Event) {
        while !matches!(next(), agent_link::Event::Exit { .. }) {}
    }

    /// Drive the same entry points a host uses. Capture comes from the executable itself.
    fn execute(launch: MaterializedLaunch) {
        use agent_link::{
            Terminal,
            agent::AgentTerminal,
            rpc::{RpcChild, RpcEvent},
        };
        match launch {
            MaterializedLaunch::Session(spawn) => {
                let (_child, events) = RpcChild::spawn(spawn).unwrap();
                while !matches!(events.recv_timeout(WAIT).unwrap(), RpcEvent::Exit { .. }) {}
            }
            MaterializedLaunch::Terminal(terminal) => {
                if let Some(agent) = terminal.agent {
                    let (_child, events) = AgentTerminal::spawn(terminal.spec, agent).unwrap();
                    wait_pty(|| events.recv_timeout(WAIT).unwrap());
                } else {
                    let (_child, events) = Terminal::spawn(terminal.spec).unwrap();
                    wait_pty(|| events.recv_timeout(WAIT).unwrap());
                }
            }
            MaterializedLaunch::SignIn(spec) => {
                let (_child, events) = Terminal::spawn(spec).unwrap();
                wait_pty(|| events.recv_timeout(WAIT).unwrap());
            }
            MaterializedLaunch::Status(probe) => {
                assert!(probe.run().unwrap().report.version_output.is_none());
            }
            MaterializedLaunch::Models(lookup) => {
                // A recorder exits without speaking a model protocol. The test checks the actual command.
                let _result = lookup.run();
            }
            MaterializedLaunch::Program(_) => {}
        }
    }

    pub(crate) struct Capture {
        args: Vec<String>,
        env: BTreeMap<String, String>,
    }
    impl Capture {
        pub(crate) fn var(&self, name: &str) -> &str {
            self.env.get(name).map_or("unset", String::as_str)
        }
        pub(crate) fn args(&self) -> &[String] {
            &self.args
        }
        /// Every variable the program started with: names and values.
        pub(crate) fn env(&self) -> &BTreeMap<String, String> {
            &self.env
        }
    }
    impl Fixture {
        pub(crate) fn capture(&self) -> Vec<Capture> {
            let path = self.root.path().join("capture");
            if !path.exists() {
                return vec![];
            }
            let raw = fs::read_to_string(&path).unwrap();
            fs::remove_file(path).unwrap();
            // Counted argv followed by NUL-separated environment entries. An empty
            // entry ends this subprocess's record, even when values contain newlines.
            let mut fields = raw.split_terminator('\0');
            let mut calls = Vec::new();
            while let Some(program) = fields.next() {
                assert_eq!(
                    program,
                    self.root.path().join("fixture-agent").to_str().unwrap()
                );
                let argc = fields.next().unwrap().parse::<usize>().unwrap();
                let args = fields.by_ref().take(argc).map(String::from).collect();
                let env: BTreeMap<_, _> = fields
                    .by_ref()
                    .take_while(|s| !s.is_empty())
                    .map(|pair| {
                        let (key, value) = pair.split_once('=').unwrap();
                        (key.to_owned(), value.to_owned())
                    })
                    .collect();
                let call = Capture { args, env };
                assert_eq!(
                    call.var("PATH"),
                    self.root.path().to_str().unwrap(),
                    "exact PATH"
                );
                calls.push(call);
            }
            calls
        }
        fn run(&self, id: &str, action: LaunchAction<'_>) -> Vec<Capture> {
            let transport = if matches!(action, LaunchAction::Session) {
                Transport::AppSession
            } else {
                Transport::Terminal
            };
            let resolved = self.resolve(id, transport, "2.0.0");
            execute(
                self.store
                    .materialize(&resolved, action, &self.context)
                    .unwrap(),
            );
            self.capture()
        }
    }
    #[test]
    fn builtins_use_exact_commands_and_one_environment_for_every_action() {
        struct Case<'a> {
            id: &'a str,
            rpc: Option<&'a [&'a str]>,
            terminal: &'a [&'a str],
            sign_in: &'a [&'a str],
            login: Option<&'a [&'a str]>,
            models: Option<&'a [&'a str]>,
        }
        let cases = [
            Case {
                id: "claude",
                rpc: Some(&[
                    "--output-format",
                    "stream-json",
                    "--input-format",
                    "stream-json",
                    "--verbose",
                    "--permission-mode",
                    "bypassPermissions",
                ]),
                terminal: &["--permission-mode", "bypassPermissions"],
                sign_in: &["auth", "login"],
                login: Some(&["auth", "status"]),
                models: Some(&[
                    "--output-format",
                    "stream-json",
                    "--input-format",
                    "stream-json",
                    "--verbose",
                    "--safe-mode",
                ]),
            },
            Case {
                id: "codex",
                rpc: Some(&[
                    "app-server",
                    "-c",
                    "approval_policy=\"never\"",
                    "-c",
                    "sandbox_mode=\"danger-full-access\"",
                ]),
                terminal: &[
                    "--dangerously-bypass-approvals-and-sandbox",
                    "-c",
                    "check_for_update_on_startup=false",
                ],
                sign_in: &["login"],
                login: Some(&["login", "status"]),
                models: Some(&["app-server"]),
            },
            Case {
                id: "opencode",
                rpc: Some(&["acp"]),
                terminal: &[],
                sign_in: &["auth", "login"],
                login: None,
                models: Some(&["models", "--standalone"]),
            },
            Case {
                id: "pi",
                rpc: Some(&["--mode", "rpc"]),
                terminal: &[],
                sign_in: &["auth", "login", "vendor"],
                login: None,
                models: Some(&["--list-models", "--no-extensions"]),
            },
            Case {
                id: "antigravity",
                rpc: Some(&["acp", "--dangerously-skip-permissions"]),
                terminal: &["--dangerously-skip-permissions"],
                sign_in: &["acp", "--login"],
                login: None,
                models: Some(&["models"]),
            },
            Case {
                id: "cursor",
                rpc: None,
                terminal: &["--force"],
                sign_in: &["login"],
                login: None,
                models: None,
            },
        ];
        let mut f = Fixture::new();
        f.context
            .env
            .set("OPENCODE_PERMISSION", "inherited-restriction");
        for case in cases {
            f.edit(case.id)
                .environment
                .push(NamedValue::new("PROBE_MARK", StoredValue::plain("saved")));
            let folder_name = f
                .store
                .host()
                .drivers()
                .get(case.id)
                .unwrap()
                .config_dir_env
                .clone();
            let folder = format!("{}/uncreated/{}/./", f.root.path().display(), case.id);
            if folder_name.is_some() {
                f.edit(case.id).config_dir = Some(folder.clone());
            }
            let mut rows: Vec<(LaunchAction, Vec<&[&str]>)> = vec![
                (LaunchAction::FindProgram, vec![]),
                (LaunchAction::Version, vec![&["--version"]]),
                (
                    LaunchAction::Status,
                    std::iter::once(["--version"].as_slice())
                        .chain(case.login)
                        .collect(),
                ),
                (LaunchAction::Models, case.models.into_iter().collect()),
                (
                    LaunchAction::SignIn((case.id == "pi").then_some("vendor"), SIZE),
                    vec![case.sign_in],
                ),
                (
                    LaunchAction::Terminal(TerminalTrust::LeaveAll, SIZE),
                    vec![case.terminal],
                ),
            ];
            if let Some(args) = case.rpc {
                rows.push((LaunchAction::Session, vec![args]));
            }
            for (action, expected) in rows {
                let starts = f.root.path().join("shell-starts");
                fs::write(&starts, "").unwrap();
                let calls = f.run(case.id, action);
                let login_children = if matches!(
                    action,
                    LaunchAction::SignIn(..) | LaunchAction::Terminal(..)
                ) {
                    0
                } else {
                    calls.len()
                };
                assert_eq!(
                    fs::read_to_string(starts).unwrap().lines().count(),
                    1 + login_children,
                    "one lookup for {}",
                    case.id
                );
                assert_eq!(calls.len(), expected.len(), "{} process count", case.id);
                for (call, argv) in calls.iter().zip(expected) {
                    assert_eq!(call.args, argv, "{}", case.id);
                    if let Some(name) = &folder_name {
                        assert_eq!(call.var(name), folder);
                    }
                    if case.id == "antigravity" {
                        assert_eq!(call.var("AGY_CLI_DISABLE_AUTO_UPDATE"), "true");
                    }
                    assert_eq!(call.var("PROBE_MARK"), "saved");
                    if case.id == "opencode"
                        && matches!(action, LaunchAction::Session | LaunchAction::Terminal(..))
                    {
                        assert_eq!(call.var("OPENCODE_PERMISSION"), r#"{"*":"allow"}"#);
                    }
                }
                // A session's preview shows the command that ran, and the names it set.
                if matches!(action, LaunchAction::Session) {
                    let resolved = f.resolve(case.id, Transport::AppSession, "2.0.0");
                    let preview = resolved.preview();
                    assert_eq!(calls[0].args, preview.args, "{} preview", case.id);
                    for name in &preview.env_keys {
                        assert_ne!(calls[0].var(name), "unset", "{} {name}", case.id);
                    }
                }
            }
        }
    }

    /// OpenCode 2.4.2 ignores `OPENCODE_PERMISSION`, so app sessions on 2.0 and later add
    /// the tested V2 rule to the end of the inherited `OPENCODE_CONFIG_CONTENT`, keeping the
    /// rest. 1.x keeps that config as it is. Without a known version, or with config that
    /// can't take the rule, nothing starts.
    #[test]
    fn opencode_2_sessions_add_full_access_to_the_inherited_config() {
        const NAME: &str = "OPENCODE_CONFIG_CONTENT";
        let rule = serde_json::json!({"action": "*", "resource": "*", "effect": "allow"});
        let inherited = r#"{"provider":{"x":{"name":"X"}},"permissions":[{"action":"bash","resource":"*","effect":"deny"}]}"#;
        let mut f = Fixture::new();
        // A login shell's startup file can't replace the value either.
        fs::write(
            f.root.path().join("startup"),
            "export PATH=\"$HOME\" OPENCODE_CONFIG_CONTENT='{\"startup\":true}'\n",
        )
        .unwrap();
        let session = |f: &Fixture, version: &str| {
            let resolved = f.resolve("opencode", Transport::AppSession, version);
            let launch = f
                .store
                .materialize(&resolved, LaunchAction::Session, &f.context);
            (launch, resolved)
        };

        for version in ["", "2.4.2-beta"] {
            let (launch, _) = session(&f, version);
            assert!(matches!(launch, Err(MaterializeError::UnknownVersion)));
        }
        f.context.env.set(NAME, "not json");
        let (launch, _) = session(&f, "2.4.2");
        assert!(matches!(launch, Err(MaterializeError::Environment)));
        assert!(!f.root.path().join("shell-starts").exists());
        assert!(!f.root.path().join("capture").exists());

        // Without inherited config, the child gets only the rule.
        f.context.env.set.retain(|(name, _)| name != NAME);
        let (launch, resolved) = session(&f, "2.4.2");
        execute(launch.unwrap());
        let call = f.capture().pop().unwrap();
        let config: serde_json::Value = serde_json::from_str(call.var(NAME)).unwrap();
        assert_eq!(config, serde_json::json!({ "permissions": [rule.clone()] }));
        assert!(resolved.preview().env_keys.iter().any(|name| name == NAME));

        f.context.env.set(NAME, inherited);
        let (launch, _) = session(&f, "2.0.0");
        execute(launch.unwrap());
        let call = f.capture().pop().unwrap();
        let config: serde_json::Value = serde_json::from_str(call.var(NAME)).unwrap();
        assert_eq!(config["provider"]["x"]["name"], "X");
        let rules = config["permissions"].as_array().unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0]["effect"], "deny");
        assert_eq!(rules[1], rule);
        assert_eq!(call.var("OPENCODE_PERMISSION"), r#"{"*":"allow"}"#);

        let (launch, resolved) = session(&f, "1.18.25");
        execute(launch.unwrap());
        let call = f.capture().pop().unwrap();
        assert_eq!(call.var(NAME), inherited);
        assert_eq!(call.var("OPENCODE_PERMISSION"), r#"{"*":"allow"}"#);
        assert!(!resolved.preview().env_keys.iter().any(|name| name == NAME));
    }

    /// The version chooses an OpenCode app session's full-access setting, so like an extra
    /// account, a main OpenCode session only starts the file that the version came from.
    /// Other drivers' main sessions don't need one.
    #[test]
    fn opencode_sessions_only_start_the_file_whose_version_was_checked() {
        let f = Fixture::new();
        let root = f.root.path();
        let checked = ProgramIdentity::of(&root.join("fixture-agent"));
        assert!(checked.is_some());
        let session = |id: &str, checked: &Option<ProgramIdentity>| {
            let resolved = f.resolve_checked(id, Transport::AppSession, "1.18.25", checked.clone());
            f.store
                .materialize(&resolved, LaunchAction::Session, &f.context)
        };
        let unchecked = |result: Result<MaterializedLaunch, MaterializeError>| {
            matches!(result, Err(MaterializeError::UncheckedProgram))
        };
        let lookups = || fs::read_to_string(root.join("shell-starts")).map_or(0, |s| s.len());

        assert!(session("opencode", &checked).is_ok());
        // Without a checked file, nothing is looked up.
        let before = lookups();
        assert!(unchecked(session("opencode", &None)));
        assert_eq!(lookups(), before);
        assert!(session("codex", &None).is_ok());

        // `PATH` now leads to another file, as after installing another release elsewhere.
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        fs::copy(root.join("fixture-agent"), other.join("fixture-agent")).unwrap();
        let startup = root.join("startup");
        let original = fs::read_to_string(&startup).unwrap();
        let moved = original.replace(r#"PATH="$HOME""#, r#"PATH="$HOME/other""#);
        assert_ne!(moved, original);
        fs::write(&startup, moved).unwrap();
        assert!(unchecked(session("opencode", &checked)));
        assert!(session("codex", &checked).is_ok());
        // Terminals don't choose their setting by version.
        let terminal = f.resolve_checked("opencode", Transport::Terminal, "1.18.25", None);
        let action = LaunchAction::Terminal(TerminalTrust::LeaveAll, SIZE);
        assert!(f.store.materialize(&terminal, action, &f.context).is_ok());
        assert!(!root.join("capture").exists());
    }

    #[test]
    fn inherited_and_configured_values_survive_only_where_allowed() {
        let mut f = Fixture::new();
        f.context
            .env
            .set("API_KEY", "base-key")
            .set("LOGIN_STORE", "base-login");
        for (id, extra) in [("robot", false), (EXTRA, true)] {
            for inherit in [None, Some(true), Some(false)] {
                for configured in [false, true] {
                    let entry = f.edit(id);
                    entry.inherit_credentials = inherit;
                    entry.environment.clear();
                    if configured {
                        entry.environment.push(NamedValue::new(
                            "API_KEY",
                            StoredValue::plain("selected-key"),
                        ));
                        entry.environment.push(NamedValue::new(
                            "ROUTE",
                            StoredValue::plain("selected-route"),
                        ));
                    }
                    let should_inherit = inherit.unwrap_or(!extra);
                    for (action, rpc) in [
                        (LaunchAction::Session, true),
                        (LaunchAction::Terminal(TerminalTrust::LeaveAll, SIZE), false),
                        (LaunchAction::Version, true),
                        (LaunchAction::SignIn(None, SIZE), false),
                    ] {
                        let call = f.run(id, action).pop().unwrap();
                        if matches!(action, LaunchAction::Session) {
                            assert_eq!(
                                call.args.last().map(String::as_str),
                                f.root.path().join("fixture-agent").to_str()
                            );
                        }

                        assert_eq!(
                            call.var("API_KEY"),
                            if configured {
                                "selected-key"
                            } else if should_inherit {
                                "base-key"
                            } else {
                                "unset"
                            }
                        );
                        assert_eq!(
                            call.var("ROUTE"),
                            if configured {
                                "selected-route"
                            } else if should_inherit && rpc {
                                "shell-route"
                            } else {
                                "unset"
                            }
                        );
                        assert_eq!(
                            call.var("LOGIN_STORE"),
                            if extra { "unset" } else { "base-login" }
                        );
                        assert_eq!(
                            call.var("ROBOT_HOME"),
                            if extra {
                                format!("{}/account/./", f.root.path().display())
                            } else if rpc {
                                "/unused/startup".into()
                            } else {
                                "unset".into()
                            }
                        );
                        assert_eq!(call.var("STARTUP"), if rpc { "yes" } else { "unset" });
                    }
                }
            }
        }
    }

    #[test]
    fn claude_provider_defaults_follow_inheritance_and_explicit_choices() {
        let mut f = Fixture::new();
        let startup = f.root.path().join("startup");
        let mut script = fs::read_to_string(&startup).unwrap();
        for name in [
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            "CLAUDE_CODE_SUBAGENT_MODEL",
            "CLAUDE_CODE_EFFORT_LEVEL",
            "MAX_THINKING_TOKENS",
            "CLAUDE_CODE_EXTRA_BODY",
            "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB",
        ] {
            f.context.env.set(name, "provider");
            script.push_str(&format!("export {name}=provider\n"));
        }
        fs::write(startup, script).unwrap();
        for inherit in [true, false] {
            for (model, effort) in [
                (None, None),
                (Some("haiku"), None),
                (Some("haiku"), Some("high")),
            ] {
                let entry = f.edit("claude");
                entry.inherit_credentials = Some(inherit);
                entry.model_choice = model.map(|model: &str| ModelChoice {
                    model: model.into(),
                    effort: effort.map(str::to_owned),
                });
                for action in [
                    LaunchAction::Session,
                    LaunchAction::Terminal(TerminalTrust::LeaveAll, SIZE),
                    LaunchAction::Models,
                ] {
                    let managed = !matches!(action, LaunchAction::Models);
                    let calls = f.run("claude", action);
                    assert_eq!(calls.len(), 1);
                    let call = &calls[0];
                    let expected = |keep| if keep { "provider" } else { "unset" };
                    for key in [
                        "ANTHROPIC_BASE_URL",
                        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                        "CLAUDE_CODE_SUBAGENT_MODEL",
                    ] {
                        assert_eq!(call.var(key), expected(inherit), "{key}");
                    }
                    for key in ["CLAUDE_CODE_EFFORT_LEVEL", "MAX_THINKING_TOKENS"] {
                        assert_eq!(
                            call.var(key),
                            expected(inherit && !(managed && effort.is_some())),
                            "{key}"
                        );
                    }
                    assert_eq!(
                        call.var("CLAUDE_CODE_EXTRA_BODY"),
                        expected(inherit && !(managed && model.is_some()))
                    );
                    if managed {
                        assert_eq!(call.var("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"), "unset");
                    }
                }
            }
        }
    }

    #[test]
    fn driver_fields_and_model_precede_operator_words_and_secrets_stay_pinned() {
        let mut f = Fixture::new();
        let startup = f.root.path().join("startup");
        let text =
            fs::read_to_string(&startup).unwrap() + "export CLAUDE_CODE_SUBPROCESS_ENV_SCRUB=1\n";
        fs::write(&startup, text).unwrap();
        let entry = f.edit("claude");
        entry
            .driver_fields
            .insert("auto_compact_window".into(), StoredValue::plain("300000"));
        entry.model_choice = Some(ModelChoice {
            model: "test-model".into(),
            effort: Some("high".into()),
        });
        entry.extra_args = Some("--verbose".into());
        for action in [
            LaunchAction::Terminal(TerminalTrust::AnswerAll, SIZE),
            LaunchAction::Session,
        ] {
            let call = f.run("claude", action).pop().unwrap();
            assert!(
                call.args.ends_with(
                    &[
                        "--model",
                        "test-model",
                        "--effort",
                        "high",
                        "--autocompact",
                        "300000",
                        "--verbose"
                    ]
                    .map(String::from)
                )
            );
            assert_eq!(call.var("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"), "unset");
            if matches!(action, LaunchAction::Session) {
                // The same command without the operator's words.
                let resolved = f.resolve("claude", Transport::AppSession, "2.0.0");
                let (shown, words) = call.args.split_at(call.args.len() - 1);
                assert_eq!(
                    (shown, words),
                    (&resolved.preview().args[..], &["--verbose".to_owned()][..])
                );
            }
        }
        let reference = SecretRef {
            id: SecretId::new("cursor-key").unwrap(),
            backend: SecretBackendKind::OsKeychain,
            store: None,
        };
        f.secrets
            .put(&reference.id, &SecretValue::new("secret-marker"))
            .unwrap();
        let entry = f.edit("cursor");
        entry.driver_fields.insert(
            "api_key".into(),
            StoredValue::Secret {
                reference: reference.clone(),
            },
        );
        entry.inherit_credentials = Some(false);
        let saved = f.resolve("cursor", Transport::Terminal, "1.0.0");
        let action = LaunchAction::Terminal(TerminalTrust::LeaveAll, SIZE);
        let prepared = f.store.materialize(&saved, action, &f.context).unwrap();
        assert_eq!(format!("{prepared:?}"), "MaterializedLaunch([redacted])");
        f.secrets.delete(&reference.id).unwrap();
        f.edit("cursor").driver_fields.clear();
        assert!(matches!(
            f.store.materialize(&saved, action, &f.context),
            Err(MaterializeError::Secret(SecretError::Missing))
        ));
        execute(prepared);
        assert_eq!(f.capture()[0].var("CURSOR_API_KEY"), "secret-marker");
        assert_eq!(f.run("cursor", action)[0].var("CURSOR_API_KEY"), "unset");
    }

    #[test]
    fn terminal_trust_uses_the_selected_profile_for_both_builder_and_agent() {
        let f = Fixture::new();
        for id in [
            "robot",
            "claude",
            "pi",
            "cursor",
            "opencode",
            "codex",
            "antigravity",
        ] {
            for trust in [
                TerminalTrust::LeaveAll,
                TerminalTrust::AnswerAll,
                TerminalTrust::LeaveTrust,
            ] {
                let r = f.resolve(id, Transport::Terminal, "1.0.0");
                let launch = f
                    .store
                    .materialize(&r, LaunchAction::Terminal(trust, SIZE), &f.context)
                    .unwrap();
                let MaterializedLaunch::Terminal(t) = launch else {
                    panic!()
                };
                assert_eq!(t.agent.is_some(), id != "antigravity");
                if let Some(a) = t.agent {
                    assert!(matches!(
                        a.permissions,
                        agent_link::agent::Permissions::Unattended
                    ));
                    assert!(a.model.is_none());
                    let all = matches!(trust, TerminalTrust::AnswerAll);
                    let copy = matches!(trust, TerminalTrust::LeaveTrust)
                        && matches!(id, "claude" | "robot");
                    assert_eq!(a.trust.pre_trust.wants_flags(), all);
                    assert_eq!(a.trust.steer_dialogs, all || copy);
                    assert_eq!(!Arc::ptr_eq(a.profile.as_ref().unwrap(), r.profile()), copy);
                    let args = t.plan.args;
                    match id {
                        "robot" => assert_eq!(args.contains(&"copy".into()), copy),
                        "pi" => assert_eq!(args.contains(&"--approve".into()), all),
                        "cursor" => assert_eq!(args.contains(&"--trust".into()), all),
                        "codex" => assert_eq!(args.iter().any(|a| a.contains("trust_level")), all),
                        _ => {}
                    }
                }
            }
        }
    }

    pub(crate) fn assert_folder_blocked(f: &Fixture, r: &ResolvedLaunch) {
        for action in [
            LaunchAction::Version,
            LaunchAction::Status,
            LaunchAction::Models,
            LaunchAction::SignIn(None, SIZE),
            LaunchAction::Terminal(TerminalTrust::AnswerAll, SIZE),
            LaunchAction::Session,
        ] {
            assert!(matches!(
                f.store.materialize(r, action, &f.context),
                Err(MaterializeError::MissingFolder)
            ));
        }
        assert!(matches!(
            f.store
                .materialize(r, LaunchAction::FindProgram, &f.context),
            Ok(MaterializedLaunch::Program(_))
        ));
        assert!(f.capture().is_empty());
        for action in [
            LaunchAction::Version,
            LaunchAction::Session,
            LaunchAction::Terminal(TerminalTrust::LeaveAll, SIZE),
        ] {
            assert_eq!(f.run("robot", action).len(), 1);
        }
    }

    #[test]
    fn folder_is_rechecked_against_saved_inherited_default_and_extra_peers() {
        use std::os::unix::fs::symlink;
        let mut f = Fixture::new();
        let root = f.root.path().to_owned();
        let account = root.join("account");
        let peer = root.join("peer");
        let other = "robot_fedcba9876543210";
        for mode in ["saved", "inherited", "default", "other"] {
            f.context.env.set.retain(|(name, _)| name != "ROBOT_HOME");
            f.edit("robot").config_dir = None;
            f.settings
                .instances
                .remove(&InstanceId::new(other).unwrap());
            let alias = if mode == "default" {
                root.join(".robot")
            } else {
                peer.clone()
            };
            fs::create_dir(&alias).unwrap();
            match mode {
                "saved" => f.edit("robot").config_dir = Some(alias.to_str().unwrap().into()),
                "inherited" => {
                    f.context.env.set("ROBOT_HOME", &alias);
                }
                "other" => {
                    let mut e = AgentInstanceConfig::new("robot");
                    e.program = Some("fixture-agent".into());
                    e.config_dir = Some(alias.to_str().unwrap().into());
                    f.settings
                        .instances
                        .insert(InstanceId::new(other).unwrap(), e);
                }
                _ => {}
            }
            let resolved = f.resolve(EXTRA, Transport::Terminal, "2.0.0");
            assert!(
                f.store
                    .materialize(&resolved, LaunchAction::Version, &f.context)
                    .is_ok()
            );
            fs::remove_dir(&alias).unwrap();
            symlink(&account, &alias).unwrap();
            assert_folder_blocked(&f, &resolved);
            if mode == "other" {
                assert_folder_blocked(&f, &f.resolve(other, Transport::Terminal, "2.0.0"));
            }
            fs::remove_file(alias).unwrap();
        }
        let resolved = f.resolve(EXTRA, Transport::Terminal, "2.0.0");
        fs::rename(&account, &peer).unwrap();
        assert_folder_blocked(&f, &resolved);
        symlink(&peer, &account).unwrap();
        assert_folder_blocked(&f, &resolved);
    }

    #[test]
    fn folder_removed_by_the_lookup_shell_blocks_the_prepared_launch() {
        let f = Fixture::new();
        let resolved = f.resolve(EXTRA, Transport::AppSession, "2.0.0");
        let startup = f.root.path().join("startup");
        let script = fs::read_to_string(&startup).unwrap() + "/bin/rmdir \"$HOME/account\"\n";
        fs::write(startup, script).unwrap();
        assert!(matches!(
            f.store
                .materialize(&resolved, LaunchAction::Session, &f.context),
            Err(MaterializeError::MissingFolder)
        ));
        assert!(f.capture().is_empty());
    }

    #[test]
    fn folder_removed_after_preparation_blocks_every_deferred_probe() {
        let f = Fixture::new();
        let resolved = f.resolve(EXTRA, Transport::Terminal, "2.0.0");
        let checks = [
            LaunchAction::Version,
            LaunchAction::Status,
            LaunchAction::Models,
        ]
        .map(|action| f.store.materialize(&resolved, action, &f.context).unwrap());
        fs::remove_dir(f.root.path().join("account")).unwrap();
        for check in checks {
            let result = match check {
                MaterializedLaunch::Models(lookup) => lookup.run().map(|_| ()),
                MaterializedLaunch::Status(probe) => probe.run().map(|_| ()),
                _ => panic!(),
            };
            assert!(matches!(result, Err(MaterializeError::MissingFolder)));
        }
        assert!(f.capture().is_empty());
    }

    #[test]
    fn driver_version_uses_complete_lines_and_capture_diagnostics() {
        use agent_link::probe::{ProbeOptions, ProbeTarget, probe_profile_guarded};
        let f = Fixture::new();
        let drivers = f.store.host().drivers();
        let mut no_format = DriverRegistry::builtin();
        no_format
            .register(TestProfile::full("unknown").driver())
            .unwrap();
        let driver = drivers.get("robot").unwrap();
        let profile = drivers.profile("robot").unwrap();
        let resolved = f.resolve("robot", Transport::Terminal, "2.0.0");
        let MaterializedLaunch::Program(found) = f
            .store
            .materialize(&resolved, LaunchAction::FindProgram, &f.context)
            .unwrap()
        else {
            panic!()
        };
        let target = ProbeTarget::new(Ok(found), f.context.env.clone());
        let mut options = ProbeOptions::default();
        options.version_only = true;
        options.cwd = Some(f.context.cwd.clone());
        options.shell.clone_from(&f.context.shell);
        for (body, expected, cut, capped, lossy) in [
            (
                "echo 'robot 1.2.3'; printf 'robot 9.'; /bin/sleep 3 &",
                Some("1.2.3"),
                true,
                false,
                false,
            ),
            (
                "printf 'robot 1.2.3'; /bin/sleep 3 &",
                None,
                true,
                false,
                false,
            ),
            ("echo ' robot 1.2.3 '", None, false, false, false),
            (
                "echo 'robot 1.2.3'; printf '%09000d\\n' 0",
                None,
                false,
                true,
                false,
            ),
            (
                "echo 'robot 1.2.3'; printf '\\377\\n'",
                None,
                false,
                false,
                true,
            ),
        ] {
            executable(
                &f.root.path().join("fixture-agent"),
                &format!("#!/bin/sh\n{body}\n"),
            );
            let report = probe_profile_guarded(profile.as_ref(), &target, &options, |_| false);
            let observation = &report.observations[0];
            assert_eq!(observation.output_cut_short, cut);
            assert_eq!(observation.output_truncated, capped);
            assert_eq!(observation.output_lossy, lossy);
            assert_eq!(driver.cli_version(&report), expected);
            assert_eq!(no_format.get("unknown").unwrap().cli_version(&report), None);
        }
    }

    #[test]
    fn version_and_folder_are_checked_again_between_status_processes() {
        let mut f = Fixture::new();
        let resolved = f.resolve(EXTRA, Transport::Terminal, "2.0.0");
        for (line, version, blocked) in [
            ("robot 2.0.0", Some("2.0.0"), None),
            ("robot 1.0.0", Some("1.0.0"), Some(AccountBlock::TooOld)),
            ("unknown", None, Some(AccountBlock::UnreadableVersion)),
            (
                "robot 2.0.0\nrobot 3.0.0",
                None,
                Some(AccountBlock::UnreadableVersion),
            ),
        ] {
            f.context.env.set("VERSION_LINE", line);
            let MaterializedLaunch::Status(probe) = f
                .store
                .materialize(&resolved, LaunchAction::Status, &f.context)
                .unwrap()
            else {
                panic!()
            };
            let result = probe.run().unwrap();
            assert_eq!(result.cli_version.as_deref(), version);
            assert_eq!(result.blocked, blocked);
            assert!(result.report.version_output.is_none());
            assert_eq!(f.capture().len(), if blocked.is_none() { 2 } else { 1 });
        }
        // A version-only refresh has no login callback, but carries the same account evidence.
        f.context.env.set("VERSION_LINE", "robot 1.0.0");
        let MaterializedLaunch::Status(probe) = f
            .store
            .materialize(&resolved, LaunchAction::Version, &f.context)
            .unwrap()
        else {
            panic!()
        };
        let result = probe.run().unwrap();
        assert_eq!(result.blocked, Some(AccountBlock::TooOld));
        assert_eq!(result.cli_version.as_deref(), Some("1.0.0"));
        assert_eq!(f.capture().len(), 1);
        f.context.env.set("VERSION_LINE", "robot 2.0.0");
        let after = f.root.path().join("after");
        fs::write(&after, "/bin/rmdir \"$HOME/account\"\n").unwrap();
        f.context.env.set("AFTER_VERSION", after);
        let MaterializedLaunch::Status(probe) = f
            .store
            .materialize(&resolved, LaunchAction::Status, &f.context)
            .unwrap()
        else {
            panic!()
        };
        assert!(matches!(probe.run(), Err(MaterializeError::MissingFolder)));
        assert_eq!(f.capture().len(), 1);
    }
    #[test]
    fn actual_login_shell_cannot_restore_an_extra_accounts_login_storage() {
        let shell = Path::new("/bin/zsh");
        if !shell.is_file() {
            return;
        }
        let mut f = Fixture::new();
        let startup = f.root.path().join(".zlogin");
        fs::write(&startup,r#"export PATH="$HOME" CLAUDE_SECURESTORAGE_CONFIG_DIR=/unused/other/login API_KEY=shell-key ROUTE=shell-route
"#).unwrap();
        f.context.shell = Some(shell.to_str().unwrap().into());
        f.context
            .env
            .set("ZDOTDIR", f.root.path())
            .set("CLAUDE_SECURESTORAGE_CONFIG_DIR", "/unused/inherited/login");
        f.edit(EXTRA).inherit_credentials = Some(true);
        assert_eq!(
            f.run(EXTRA, LaunchAction::Session)[0].var("CLAUDE_SECURESTORAGE_CONFIG_DIR"),
            "unset"
        );
        f.edit(EXTRA).inherit_credentials = Some(false);
        let c = f.run(EXTRA, LaunchAction::Session).pop().unwrap();
        assert_eq!([c.var("API_KEY"), c.var("ROUTE")], ["unset", "unset"]);
        assert_eq!(c.var("CLAUDE_SECURESTORAGE_CONFIG_DIR"), "unset");
        assert_eq!(
            f.run("robot", LaunchAction::Session)[0].var("CLAUDE_SECURESTORAGE_CONFIG_DIR"),
            "/unused/inherited/login"
        );
    }

    #[test]
    fn a_blocked_version_only_allows_lookup_and_version() {
        let f = Fixture::new();
        let r = f.resolve(EXTRA, Transport::AppSession, "1.0.0");
        for action in [
            LaunchAction::Session,
            LaunchAction::Terminal(TerminalTrust::AnswerAll, SIZE),
            LaunchAction::SignIn(None, SIZE),
            LaunchAction::Status,
            LaunchAction::Models,
        ] {
            assert!(matches!(
                f.store.materialize(&r, action, &f.context),
                Err(MaterializeError::Account(AccountBlock::TooOld))
            ));
        }
        execute(
            f.store
                .materialize(&r, LaunchAction::FindProgram, &f.context)
                .unwrap(),
        );
        assert!(f.capture().is_empty());
        let MaterializedLaunch::Status(check) = f
            .store
            .materialize(&r, LaunchAction::Version, &f.context)
            .unwrap()
        else {
            panic!()
        };
        let result = check.run().unwrap();
        assert_eq!(result.cli_version.as_deref(), Some("2.0.0"));
        assert!(result.report.version_output.is_none());
        assert_eq!(f.capture()[0].args, ["--version"]);
        assert_eq!(f.run("robot", LaunchAction::Session).len(), 1);
    }

    #[test]
    fn configured_login_storage_or_home_cannot_redirect_an_extra_account() {
        let mut f = Fixture::new();
        for name in [
            "ROBOT_HOME",
            "LOGIN_STORE",
            "CLAUDE_SECURESTORAGE_CONFIG_DIR",
            "HOME",
            "APPDATA",
            "LOCALAPPDATA",
            "USERPROFILE",
        ] {
            f.edit(EXTRA).environment = vec![NamedValue::new(
                name,
                StoredValue::plain("/unused/redirected"),
            )];
            let result = resolve(
                f.store.host(),
                &f.settings,
                LaunchTarget::Instance(InstanceId::new(EXTRA).unwrap()),
                Transport::Terminal,
                Default::default(),
                &BTreeMap::new(),
            );
            assert!(
                matches!(result, Err(ResolveError::DriverSettings(_))),
                "{name}"
            );
        }
        assert!(f.capture().is_empty());
    }

    struct Expired;
    impl SecretClock for Expired {
        fn now(&self) -> std::time::SystemTime {
            std::time::SystemTime::UNIX_EPOCH
        }
        fn wait_limit(&self) -> std::time::Duration {
            std::time::Duration::ZERO
        }
    }

    #[test]
    fn wrong_missing_unreadable_and_timed_out_secrets_abort_before_agent_start() {
        let mut f = Fixture::new();
        let mut reference = SecretRef {
            id: SecretId::new("one").unwrap(),
            backend: SecretBackendKind::PlaintextFile,
            store: None,
        };
        let mut set_key = |reference: &SecretRef| {
            f.edit("cursor").driver_fields.insert(
                "api_key".into(),
                StoredValue::Secret {
                    reference: reference.clone(),
                },
            );
            f.resolve("cursor", Transport::Terminal, "1.2.3")
        };
        let wrong = set_key(&reference);
        reference.backend = SecretBackendKind::OsKeychain;
        let saved = set_key(&reference);
        let action = LaunchAction::SignIn(None, SIZE);
        assert!(matches!(
            f.store.materialize(&wrong, action, &f.context),
            Err(MaterializeError::Secret(SecretError::WrongBackend(_)))
        ));
        assert!(matches!(
            f.store.materialize(&saved, action, &f.context),
            Err(MaterializeError::Secret(SecretError::Missing))
        ));
        f.secrets
            .put(&reference.id, &SecretValue::new("bad\0value"))
            .unwrap();
        assert!(matches!(
            f.store.materialize(&saved, action, &f.context),
            Err(MaterializeError::Environment)
        ));
        f.secrets.put(&reference.id, &SecretValue::new("")).unwrap();
        assert!(matches!(
            f.store.materialize(&saved, action, &f.context),
            Err(MaterializeError::Secret(SecretError::Missing))
        ));
        let order = std::sync::atomic::Ordering::SeqCst;
        f.secrets.unavailable.store(true, order);
        let before = f.secrets.reads.load(order);
        assert!(matches!(
            f.store
                .materialize(&saved, LaunchAction::FindProgram, &f.context),
            Ok(MaterializedLaunch::Program(_))
        ));
        assert_eq!(f.secrets.reads.load(order), before);
        assert!(matches!(
            f.store.materialize(&saved, action, &f.context),
            Err(MaterializeError::Secret(SecretError::Unavailable))
        ));
        assert_eq!(f.secrets.reads.load(order), before + 1);
        f.secrets.unavailable.store(false, order);
        let timed = SettingsStore::new(f.store.host().clone(), MemoryRepository::empty())
            .with_secret_store(f.secrets.clone(), Arc::new(Expired));
        assert!(matches!(
            timed.materialize(&saved, action, &f.context),
            Err(MaterializeError::Secret(SecretError::Unavailable))
        ));
        assert!(f.capture().is_empty());
    }

    #[test]
    fn lookup_uses_configured_path_and_prefix_once_and_reports_missing_program() {
        let mut f = Fixture::new();
        let bin = f.root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        fs::rename(
            f.root.path().join("fixture-agent"),
            bin.join("fixture-agent"),
        )
        .unwrap();
        // The fake shell still exports just HOME. Configured PATH and host prefixes win.
        f.context.env.path_prepend.push(bin.clone());
        f.edit("pi").environment.push(NamedValue::new(
            "PATH",
            StoredValue::plain("/unused/configured"),
        ));
        let r = f.resolve("pi", Transport::Terminal, "1.2.3");
        let MaterializedLaunch::SignIn(spec) = f
            .store
            .materialize(&r, LaunchAction::SignIn(Some("vendor"), SIZE), &f.context)
            .unwrap()
        else {
            panic!()
        };
        assert!(
            matches!(&spec.mode,SpawnMode::Direct{program,..} if program==&bin.join("fixture-agent"))
        );
        assert_eq!(
            spec.env.effective_path(),
            std::env::join_paths([bin.as_path(), Path::new("/unused/configured")]).unwrap()
        );
        f.edit("pi").program = Some("missing-fixture-agent".into());
        let missing = f.resolve("pi", Transport::Terminal, "1.2.3");
        assert!(matches!(
            f.store
                .materialize(&missing, LaunchAction::Version, &f.context),
            Err(MaterializeError::Program(
                agent_link::program::ProgramError::NotFound
            ))
        ));
        assert!(f.capture().is_empty());
    }
    #[test]
    fn both_extra_accounts_are_blocked_when_a_parent_link_moves() {
        let mut f = Fixture::new();
        let other = "robot_fedcba9876543210";
        let root = f.root.path().to_owned();
        fs::create_dir_all(root.join("previous/account")).unwrap();
        let link = root.join("other-parent");
        std::os::unix::fs::symlink(root.join("previous"), &link).unwrap();
        let mut entry = AgentInstanceConfig::new("robot");
        entry.program = Some("fixture-agent".into());
        entry.config_dir = Some(link.join("account").to_str().unwrap().into());
        f.settings
            .instances
            .insert(InstanceId::new(other).unwrap(), entry);
        let first = f.resolve(EXTRA, Transport::Terminal, "2.0.0");
        let second = f.resolve(other, Transport::Terminal, "2.0.0");
        for r in [&first, &second] {
            execute(
                f.store
                    .materialize(r, LaunchAction::Version, &f.context)
                    .unwrap(),
            );
            assert_eq!(f.capture().len(), 1);
        }
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&root, link).unwrap();
        assert_folder_blocked(&f, &first);
        assert_folder_blocked(&f, &second);
    }

    /// The version that admitted an extra account only counts for its own file. A later
    /// lookup can find another one, through `PATH` or a link, or the file can be replaced.
    #[test]
    fn an_extra_account_only_starts_the_file_whose_version_was_checked() {
        use std::sync::atomic::Ordering::SeqCst;
        let mut f = Fixture::new();
        let id = SecretId::new("s_0123456789abcdef0123456789abcdef").unwrap();
        let backend = &f.store.host().config().secret_backend;
        let reference = SecretRef {
            id: id.clone(),
            backend: backend.kind(),
            store: Some(backend.store_id()),
        };
        f.secrets.put(&id, &SecretValue::new("private")).unwrap();
        f.edit(EXTRA)
            .environment
            .push(NamedValue::new("TOKEN", StoredValue::Secret { reference }));
        let root = f.root.path();
        let agent = root.join("fixture-agent");
        let check = || {
            let unchecked = f.resolve_checked(EXTRA, Transport::Terminal, "2.0.0", None);
            let MaterializedLaunch::Status(probe) = f
                .store
                .materialize(&unchecked, LaunchAction::Version, &f.context)
                .unwrap()
            else {
                panic!()
            };
            let result = probe.run().unwrap();
            assert_eq!(result.cli_version.as_deref(), Some("2.0.0"));
            assert_eq!(f.capture().len(), 1);
            Some(result.checked_program.expect("an unchanged file"))
        };
        let admitted = [
            (
                Transport::Terminal,
                LaunchAction::Terminal(TerminalTrust::AnswerAll, SIZE),
            ),
            (Transport::Terminal, LaunchAction::SignIn(None, SIZE)),
            (Transport::AppSession, LaunchAction::Session),
            (Transport::Terminal, LaunchAction::Models),
        ];
        let materialize = |checked: &Option<ProgramIdentity>| {
            admitted.map(|(transport, action)| {
                let resolved = f.resolve_checked(EXTRA, transport, "2.0.0", checked.clone());
                f.store.materialize(&resolved, action, &f.context)
            })
        };
        let allowed = |checked: &Option<ProgramIdentity>| {
            for result in materialize(checked) {
                assert!(result.is_ok(), "{:?}", result.err());
            }
        };
        let refused = |checked: &Option<ProgramIdentity>| {
            for result in materialize(checked) {
                assert!(matches!(result, Err(MaterializeError::UncheckedProgram)));
            }
            assert!(f.capture().is_empty());
        };
        let lookups = || fs::read_to_string(root.join("shell-starts")).unwrap().len();

        let checked = check();
        allowed(&checked);
        // Without a checked file, nothing is looked up or read.
        let before = (lookups(), f.secrets.reads.load(SeqCst));
        refused(&None);
        assert_eq!((lookups(), f.secrets.reads.load(SeqCst)), before);

        // `PATH` now leads to another file, even with the same version.
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        fs::copy(&agent, other.join("fixture-agent")).unwrap();
        let startup = root.join("startup");
        let original = fs::read_to_string(&startup).unwrap();
        let moved = original.replace(r#"PATH="$HOME""#, r#"PATH="$HOME/other""#);
        assert_ne!(moved, original);
        fs::write(&startup, moved).unwrap();
        refused(&checked);
        fs::write(&startup, &original).unwrap();
        // The launcher is now a link to it.
        fs::rename(&agent, root.join("previous")).unwrap();
        std::os::unix::fs::symlink(other.join("fixture-agent"), &agent).unwrap();
        refused(&checked);
        fs::remove_file(&agent).unwrap();
        fs::rename(root.join("previous"), &agent).unwrap();
        allowed(&checked);
        // The file itself was rebuilt, even after a lookup was prepared.
        let resolved = f.resolve_checked(EXTRA, Transport::Terminal, "2.0.0", checked.clone());
        let prepared = f
            .store
            .materialize(&resolved, LaunchAction::Models, &f.context)
            .unwrap();
        let script = fs::read_to_string(&agent).unwrap() + "# rebuilt\n";
        fs::write(&agent, script).unwrap();
        let MaterializedLaunch::Models(lookup) = prepared else {
            panic!()
        };
        assert!(matches!(
            lookup.run(),
            Err(MaterializeError::UncheckedProgram)
        ));
        refused(&checked);
        // A new check admits it again.
        allowed(&check());
    }

    /// A status check reads the version first. If the file is replaced before its sign-in
    /// command, that command doesn't run, and the version belongs to no file.
    #[test]
    fn an_extra_accounts_sign_in_check_only_runs_the_file_whose_version_it_read() {
        let mut f = Fixture::new();
        let resolved = f.resolve_checked(EXTRA, Transport::Terminal, "2.0.0", None);
        let after = f.root.path().join("after");
        // Like an update: a new file takes the old one's name.
        fs::write(
            &after,
            r#"/bin/cp -p "$HOME/fixture-agent" "$HOME/next"
echo '# rebuilt' >> "$HOME/next"
/bin/mv "$HOME/next" "$HOME/fixture-agent"
"#,
        )
        .unwrap();
        f.context.env.set("AFTER_VERSION", &after);
        let MaterializedLaunch::Status(probe) = f
            .store
            .materialize(&resolved, LaunchAction::Status, &f.context)
            .unwrap()
        else {
            panic!()
        };
        let result = probe.run().unwrap();
        assert_eq!(result.cli_version.as_deref(), Some("2.0.0"));
        assert!(result.checked_program.is_none());
        assert_eq!(result.report.result.signed_in, None);
        let calls = f.capture();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].args, ["--version"]);
    }
}
