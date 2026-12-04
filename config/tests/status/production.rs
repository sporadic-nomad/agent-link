//! End-to-end subprocess tests. All programs and homes are private fixtures.
use super::*;
use agent_link::agent::{LoginCheck, SeparationEvidence};
use agent_link::env::EnvPolicy;
use common::TestProfile;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

struct Programs {
    root: tempfile::TempDir,
    repo: Arc<MemoryRepository>,
    settings: AgentSettings,
    coordinator: StatusCoordinator,
    store: SettingsStore,
}
impl Programs {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let mut drivers = DriverRegistry::builtin_on(Platform::new("fixture", "cpu"));
        const EVIDENCE: &[SeparationEvidence] = &[SeparationEvidence::passed(
            "2.0.0",
            "fixture",
            "cpu",
            "2026-01-01",
        )];
        let robot = TestProfile {
            evidence: EVIDENCE,
            login_check: Some(LoginCheck {
                args: &["status"],
                signed_out_marker: "signed out",
            }),
            keys: &["FIXTURE_KEY"],
            routing: &["FIXTURE_PROVIDER"],
            config_dir: Some("ROBOT_HOME"),
            default_config_dir: Some(".robot"),
            shared_logins: &[".shared-login"],
            ..TestProfile::full("robot")
        };
        drivers
            .register(robot.driver().with_version_line("robot ", ""))
            .unwrap();
        let host = Host::new(
            HostConfig::new(
                vec![],
                path.join("accounts"),
                SecretBackendConfig::OsKeychain {
                    service: "fixture".into(),
                },
            ),
            drivers,
        )
        .unwrap();
        let mut settings = AgentSettings::new(host.drivers());
        for it in settings.instances.values_mut() {
            it.enabled = false;
        }
        let repo = MemoryRepository::empty();
        let mut context = LaunchContext::new(path);
        context.shell = Some("/bin/sh".into());
        context.env = EnvPolicy {
            inherit: false,
            ..Default::default()
        };
        context
            .env
            .set("HOME", path)
            .set("PATH", "/usr/bin:/bin")
            .set("CALLS", path.join("calls"))
            .set("FIXTURE", path);
        let store = SettingsStore::new(host, repo.clone());
        let coordinator =
            StatusCoordinator::new(store.clone(), context, Instant::now, |_| {}).unwrap();
        fs::write(path.join("calls"), "").unwrap();
        Self {
            root,
            repo,
            settings,
            coordinator,
            store,
        }
    }
    fn save(&self, revision: u64) {
        self.repo
            .put(revision, serde_json::to_string(&self.settings).unwrap());
    }
    fn program(&mut self, which: &str, body: &str) {
        let path = self.root.path().join("stub-agent");
        executable(&path, body);
        let it = self.settings.instances.get_mut(&id(which)).unwrap();
        it.enabled = true;
        it.program = Some(path.to_str().unwrap().into());
    }
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.root.path().join("calls"))
            .unwrap()
            .lines()
            .map(String::from)
            .collect()
    }
    /// Starts another engine for OpenCode whose host also has `variables`, and returns the
    /// first model in the row it leaves.
    fn first_model_with(&self, variables: &[(&str, &str)]) -> String {
        let path = self.root.path();
        let mut ctx = LaunchContext::new(path);
        ctx.shell = Some("/bin/sh".into());
        ctx.env.inherit = false;
        ctx.env
            .set("HOME", path)
            .set("PATH", "/usr/bin:/bin")
            .set("CALLS", path.join("calls"));
        for (name, value) in variables {
            ctx.env.set(name, value);
        }
        let c = StatusCoordinator::new(self.store.clone(), ctx, Instant::now, |_| {}).unwrap();
        c.start().unwrap();
        c.wait_idle(WAIT).unwrap();
        let row = self
            .repo
            .load_model_cache(&id("opencode"))
            .unwrap()
            .unwrap();
        row.result.unwrap().models[0].id.clone()
    }
    fn refresh(&self, which: &InstanceId) -> CheckedStatus {
        self.coordinator.refresh(which).unwrap();
        self.coordinator.wait_idle(WAIT).unwrap();
        self.coordinator.status(which).unwrap().unwrap()
    }
}
fn executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn materializes_both_programs_and_replaces_the_version_with_an_unreadable_observation() {
    let mut p = Programs::new();
    p.program(
        "opencode",
        r#"#!/bin/sh
echo "$*" >> "$CALLS"
case "$1" in
--version) echo "unrelated banner v9.9.9"; cat "$FIXTURE/version";;
models) echo "fixture/model";;
*) exit 4;;
esac
"#,
    );
    let version = p.root.path().join("version");
    fs::write(&version, "opencode v2.4.2\n").unwrap();
    p.save(1);
    let which = id("opencode");
    let e = p.refresh(&which).result.unwrap();
    assert_eq!(e.cli_version.as_deref(), Some("2.4.2"));
    assert_eq!(p.calls(), ["--version", "models --standalone"]);
    let row = p.repo.load_model_cache(&which).unwrap().unwrap();
    assert_eq!(row.result.unwrap().models[0].id, "fixture/model");
    fs::write(version, "opencode v2.4.2\nopencode v3.0.0\n").unwrap();
    assert!(p.refresh(&which).result.unwrap().cli_version.is_none());
    let latest = p.repo.load_model_cache(&which).unwrap().unwrap();
    assert_eq!(row.fingerprint, latest.fingerprint);
    assert_eq!(
        p.calls(),
        [
            "--version",
            "models --standalone",
            "--version",
            "models --standalone"
        ]
    );
}

/// An OpenCode app session starts from the coordinator's evidence. 1.18.25 prints only its
/// number and 2.4.2 prints `opencode v2.4.2`, and the session's full-access setting depends
/// on which one runs. After an upgrade, the old evidence starts nothing until a new check
/// reads the new file.
#[test]
fn opencode_sessions_start_only_the_file_whose_checked_version_chose_their_access() {
    use agent_link::rpc::{RpcChild, RpcEvent};
    let mut p = Programs::new();
    let path = p.root.path().to_owned();
    let stub = |version: &str| {
        format!(
            r#"#!/bin/sh
echo "$1" >> "$CALLS"
case "$1" in
--version) echo '{version}';;
models) echo fixture/model;;
acp) printf '%s\n%s\n' "${{OPENCODE_PERMISSION-unset}}" "${{OPENCODE_CONFIG_CONTENT-unset}}" > "$FIXTURE/session";;
esac
"#
        )
    };
    p.program("opencode", &stub("1.18.25"));
    p.save(1);
    let which = id("opencode");
    let mut context = LaunchContext::new(&path);
    context.shell = Some("/bin/sh".into());
    context.env.inherit = false;
    context
        .env
        .set("HOME", &path)
        .set("PATH", "/usr/bin:/bin")
        .set("CALLS", path.join("calls"))
        .set("FIXTURE", &path);
    let resolved = |cli_version: Option<String>, checked_program| {
        let status = LaunchStatus {
            cli_version,
            checked_program,
            ..Default::default()
        };
        let target = LaunchTarget::Instance(which.clone());
        let status = std::collections::BTreeMap::from([(which.clone(), status)]);
        let host = p.store.host();
        resolve(
            host,
            &p.settings,
            target,
            Transport::AppSession,
            Default::default(),
            &status,
        )
        .unwrap()
    };
    let checked = |e: &CheckEvidence| resolved(e.cli_version.clone(), e.checked_program.clone());
    // The values of `OPENCODE_PERMISSION` and `OPENCODE_CONFIG_CONTENT` the session got.
    let session = |launch: &ResolvedLaunch| {
        let ready = p
            .store
            .materialize(launch, LaunchAction::Session, &context)?;
        let MaterializedLaunch::Session(spawn) = ready else {
            panic!("expected an app session")
        };
        let (_child, events) = RpcChild::spawn(spawn).unwrap();
        while !matches!(events.recv_timeout(WAIT).unwrap(), RpcEvent::Exit { .. }) {}
        let text = fs::read_to_string(path.join("session")).unwrap();
        fs::remove_file(path.join("session")).unwrap();
        let (permission, config) = text.trim_end().split_once('\n').unwrap();
        Ok::<_, MaterializeError>((permission.to_owned(), config.to_owned()))
    };
    let allow_all = r#"{"*":"allow"}"#.to_owned();

    let first = p.refresh(&which).result.unwrap();
    assert_eq!(first.cli_version.as_deref(), Some("1.18.25"));
    assert!(first.checked_program.is_some());
    let old = checked(&first);
    assert_eq!(session(&old).unwrap(), (allow_all.clone(), "unset".into()));
    // A version without the file it came from starts nothing.
    let unchecked = resolved(first.cli_version.clone(), None);
    assert!(matches!(
        session(&unchecked),
        Err(MaterializeError::UncheckedProgram)
    ));

    // An upgrade replaces the file. The 1.x evidence would give it only a setting that
    // 2.4.2 ignores, so it starts nothing.
    let next = path.join("next");
    fs::write(&next, stub("opencode v2.4.2")).unwrap();
    fs::set_permissions(&next, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(&next, path.join("stub-agent")).unwrap();
    assert!(matches!(
        session(&old),
        Err(MaterializeError::UncheckedProgram)
    ));
    assert!(!path.join("session").exists());

    // A new check reads the new file, and the session gets the 2.x rule as well.
    let second = p.refresh(&which).result.unwrap();
    assert_eq!(second.cli_version.as_deref(), Some("2.4.2"));
    let (permission, config) = session(&checked(&second)).unwrap();
    assert_eq!(permission, allow_all);
    let config: serde_json::Value = serde_json::from_str(&config).unwrap();
    assert_eq!(
        config,
        serde_json::json!({"permissions": [{"action": "*", "resource": "*", "effect": "allow"}]})
    );
    let calls = p.calls();
    assert_eq!(calls.iter().filter(|call| *call == "acp").count(), 2);
    assert_eq!(calls.iter().filter(|call| *call == "--version").count(), 2);
}

#[test]
fn a_real_exit_127_is_inconclusive_and_only_a_confirmed_start_failure_blocks() {
    let mut p = Programs::new();
    let which = id("opencode");
    p.program("opencode", "#!/bin/sh\nexit 127\n");
    p.save(1);
    assert_eq!(p.refresh(&which).launch_block, None);
    p.program("opencode", "#!/no-such-fixture-interpreter\n");
    let status = p.refresh(&which);
    // zsh and ksh can leave exec without returning or running the EXIT trap.
    let may_omit_marker = std::process::Command::new("/bin/sh")
        .env_clear()
        .args([
            "-c",
            r#"case ${ZSH_VERSION-}${KSH_VERSION-} in '') exit 1;; esac"#,
        ])
        .status()
        .unwrap()
        .success();
    if may_omit_marker && status.launch_block.is_none() {
        assert_eq!(status.result.unwrap().program, ProgramState::Unknown);
    } else {
        assert_eq!(status.launch_block, Some(CheckFailure::CannotStart));
    }
    fs::remove_file(p.root.path().join("stub-agent")).unwrap();
    assert_eq!(
        p.coordinator.before_launch(&which).unwrap_err(),
        CheckFailure::MissingProgram
    );
    assert!(
        p.repo
            .load_model_cache(&which)
            .unwrap()
            .unwrap()
            .result
            .is_err()
    );
}

#[test]
fn version_only_until_corrected_and_shared_linked_or_missing_folders_run_nothing() {
    let mut p = Programs::new();
    let extra = id("robot_0123456789abcdef");
    let path = p.root.path().to_owned();
    let folder = path.join("account");
    fs::create_dir(&folder).unwrap();
    p.program(
        "robot",
        r#"#!/bin/sh
echo "$1" >> "$CALLS"
case "$1" in
--version) echo "banner 9.9.9"; cat "$FIXTURE/version";;
status) echo "signed out"; exit 1;;
esac
"#,
    );
    let mut it = p.settings.instances[&id("robot")].clone();
    it.config_dir = Some(folder.to_str().unwrap().into());
    p.settings.instances.insert(extra.clone(), it);
    p.save(1);
    fs::write(path.join("version"), "robot 1.0.0\n").unwrap();
    assert_eq!(
        p.refresh(&extra).launch_block,
        Some(CheckFailure::Account(AccountBlock::TooOld))
    );
    fs::write(path.join("version"), "other 9.9.9\n").unwrap();
    let status = p.coordinator.check_before_launch(&extra).unwrap();
    assert_eq!(
        status.launch_block,
        Some(CheckFailure::Account(AccountBlock::UnreadableVersion))
    );
    assert!(status.result.unwrap().cli_version.is_none());
    fs::write(path.join("version"), "robot 2.0.0\n").unwrap();
    assert_eq!(
        p.coordinator.before_launch(&extra).unwrap_err(),
        CheckFailure::SignedOut
    );
    assert_eq!(
        p.calls(),
        ["--version", "--version", "--version", "--version", "status"]
    );
    assert!(p.repo.load_model_cache(&extra).unwrap().is_none());
    let it = p.settings.instances.get_mut(&extra).unwrap();
    it.environment.push(NamedValue::new(
        "FIXTURE_PROVIDER",
        StoredValue::plain("configured"),
    ));
    p.save(2);
    assert!(p.coordinator.before_launch(&extra).is_ok());
    p.coordinator.wait_idle(WAIT).unwrap();
    assert!(p.repo.load_model_cache(&extra).unwrap().is_some());
    let count = p.calls().len();
    // Main default and the extra account now refer to one directory.
    symlink(&folder, path.join(".robot")).unwrap();
    assert_eq!(
        p.refresh(&extra).launch_block,
        Some(CheckFailure::MissingFolder)
    );
    fs::remove_file(path.join(".robot")).unwrap();
    fs::rename(&folder, path.join("elsewhere")).unwrap();
    assert_eq!(
        p.refresh(&extra).launch_block,
        Some(CheckFailure::MissingFolder)
    );
    symlink(path.join("elsewhere"), &folder).unwrap();
    assert_eq!(
        p.refresh(&extra).launch_block,
        Some(CheckFailure::MissingFolder)
    );
    assert_eq!(p.calls().len(), count);
    assert_eq!(p.refresh(&id("robot")).launch_block, None);
    assert_eq!(&p.calls()[count..], ["--version", "status"]);
}

/// `MissingFolder` covers every folder problem, so a snapshot also needs the reason.
#[test]
fn a_blocked_account_keeps_the_reason_its_folder_failed() {
    let mut p = Programs::new();
    let extra = id("robot_0123456789abcdef");
    let path = p.root.path().to_owned();
    let folder = path.join("account");
    fs::create_dir(&folder).unwrap();
    p.program(
        "robot",
        "#!/bin/sh\necho \"$1\" >> \"$CALLS\"\necho \"robot 2.0.0\"\n",
    );
    let mut it = p.settings.instances[&id("robot")].clone();
    it.config_dir = Some(folder.to_str().unwrap().into());
    p.settings.instances.insert(extra.clone(), it);
    p.save(1);
    let problem = |p: &Programs| {
        let status = p.refresh(&extra);
        let is_blocked = status.launch_block == Some(CheckFailure::MissingFolder);
        assert_eq!(is_blocked, status.folder_problem.is_some());
        status.folder_problem
    };
    assert_eq!(problem(&p), None);
    let count = p.calls().len();

    symlink(&folder, path.join(".robot")).unwrap();
    assert_eq!(problem(&p), Some(FolderProblem::Shared));
    // Sharing never blocks the main account.
    let main = p.refresh(&id("robot"));
    assert_eq!((main.launch_block, main.folder_problem), (None, None));
    let main_calls = p.calls().len();
    fs::remove_file(path.join(".robot")).unwrap();

    fs::rename(&folder, path.join("elsewhere")).unwrap();
    assert_eq!(problem(&p), Some(FolderProblem::Missing));
    symlink(path.join("elsewhere"), &folder).unwrap();
    assert_eq!(problem(&p), Some(FolderProblem::Link));
    fs::remove_file(&folder).unwrap();
    fs::write(&folder, "").unwrap();
    assert_eq!(problem(&p), Some(FolderProblem::NotFolder));
    assert!(main_calls > count);
    assert_eq!(p.calls().len(), main_calls);

    fs::remove_file(&folder).unwrap();
    fs::rename(path.join("elsewhere"), &folder).unwrap();
    assert_eq!(problem(&p), None);

    // A login that every account would share, whatever its folder.
    let calls = p.calls().len();
    fs::create_dir(path.join(".shared-login")).unwrap();
    assert_eq!(problem(&p), Some(FolderProblem::SharedLogin));
    assert_eq!(p.calls().len(), calls);
    let main = p.refresh(&id("robot"));
    assert_eq!((main.launch_block, main.folder_problem), (None, None));
}

#[test]
fn a_revision_change_between_version_and_login_stops_the_second_command() {
    let mut p = Programs::new();
    p.program(
        "robot",
        r#"#!/bin/sh
echo "$1" >> "$CALLS"
if test "$1" = --version; then
    touch "$FIXTURE/started"
    while ! test -f "$FIXTURE/release"; do sleep 0.02; done
    echo "robot 2.0.0"
fi
"#,
    );
    p.save(1);
    let robot = id("robot");
    p.coordinator.start().unwrap();
    let deadline = Instant::now() + WAIT;
    while !p.root.path().join("started").exists() {
        assert!(Instant::now() < deadline, "version command did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    p.settings.instances.get_mut(&robot).unwrap().enabled = false;
    p.save(2);
    fs::write(p.root.path().join("release"), "").unwrap();
    p.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(p.calls(), ["--version"]);
    assert!(p.repo.load_model_cache(&robot).unwrap().is_none());
}

#[test]
fn shell_specific_path_session_id_and_host_cwd_reuse_the_same_executable() {
    let mut p = Programs::new();
    let path = p.root.path().to_owned();
    p.program("opencode", "#!/bin/sh\necho \"$1\" >> \"$CALLS\"\ncase $1 in --version) echo 'opencode v2.4.2';; models) echo fixture/model;; esac\n");
    p.settings
        .instances
        .get_mut(&id("opencode"))
        .unwrap()
        .program = Some("fixture-agent".into());
    p.save(1);
    // Each login resolves through a different symlink to the same executable.
    let shell = path.join("fixture-sh");
    executable(
        &shell,
        r#"#!/bin/sh
dir="$HOME/$$"
/bin/mkdir "$dir" && /bin/ln -s "$HOME/stub-agent" "$dir/fixture-agent" || exit 1
export PATH="$dir:/usr/bin:/bin"
for line do :; done
exec /bin/sh -c "$line"
"#,
    );
    for session in ["first", "second"] {
        let cwd = path.join(session);
        fs::create_dir(&cwd).unwrap();
        let mut ctx = LaunchContext::new(&cwd);
        ctx.shell = Some(shell.to_str().unwrap().into());
        ctx.env.inherit = false;
        ctx.env
            .set("HOME", &path)
            .set("CALLS", path.join("calls"))
            .set("TERM_SESSION_ID", session);
        let c = StatusCoordinator::new(p.store.clone(), ctx, Instant::now, |_| {}).unwrap();
        c.start().unwrap();
        c.wait_idle(WAIT).unwrap();
        assert!(
            p.repo
                .load_model_cache(&id("opencode"))
                .unwrap()
                .unwrap()
                .result
                .is_ok()
        );
    }
    assert_eq!(p.calls(), ["--version", "models", "--version"]);
}

/// Engines with the same program, home and settings can still give it other providers'
/// credentials, and then it can list other models. Each one only uses its own list.
#[test]
fn engines_with_other_inherited_credentials_never_share_a_model_list() {
    let mut p = Programs::new();
    p.program(
        "opencode",
        r#"#!/bin/sh
echo "$1" >> "$CALLS"
case $1 in
--version) echo 'opencode v2.4.2';;
models) echo "fixture/${OPENAI_API_KEY:-none}-${ANTHROPIC_API_KEY:-none}";;
esac
"#,
    );
    p.save(1);
    let check = |variables: &[(&str, &str)]| p.first_model_with(variables);
    assert_eq!(check(&[("OPENAI_API_KEY", "one")]), "fixture/one-none");
    // The same values, or other variables, use the same list.
    let same = [("OPENAI_API_KEY", "one"), ("TERM_SESSION_ID", "other")];
    assert_eq!(check(&same), "fixture/one-none");
    assert_eq!(check(&[("ANTHROPIC_API_KEY", "two")]), "fixture/none-two");
    assert_eq!(check(&[("OPENAI_API_KEY", "three")]), "fixture/three-none");
    // A routing variable chooses where requests go.
    let routed = [("OPENAI_API_KEY", "three"), ("AWS_REGION", "elsewhere")];
    assert_eq!(check(&routed), "fixture/three-none");
    // Only the second engine reuses a list.
    let expected = [
        "--version",
        "models",
        "--version",
        "--version",
        "models",
        "--version",
        "models",
        "--version",
        "models",
    ];
    assert_eq!(p.calls(), expected);
}

/// OpenCode's inherited config can add providers, so engines whose config differs never
/// share a list either, even with the same program, home, settings and credentials.
#[test]
fn engines_with_other_inherited_config_never_share_a_model_list() {
    let mut p = Programs::new();
    p.program(
        "opencode",
        r#"#!/bin/sh
echo "$1" >> "$CALLS"
case $1 in
--version) echo 'opencode v2.4.2';;
models) echo "fixture/${OPENCODE_CONFIG:-none}-${OPENCODE_CONFIG_CONTENT:-none}";;
esac
"#,
    );
    p.save(1);
    let check = |variables: &[(&str, &str)]| p.first_model_with(variables);
    assert_eq!(check(&[("OPENCODE_CONFIG", "one")]), "fixture/one-none");
    assert_eq!(check(&[("OPENCODE_CONFIG", "one")]), "fixture/one-none");
    assert_eq!(
        check(&[("OPENCODE_CONFIG_CONTENT", "two")]),
        "fixture/none-two"
    );
    assert_eq!(check(&[]), "fixture/none-none");
    // Only the second engine reuses a list.
    let expected = [
        "--version",
        "models",
        "--version",
        "--version",
        "models",
        "--version",
        "models",
    ];
    assert_eq!(p.calls(), expected);
}

/// Tells the test below that it's an engine's own process, and which folder it shares.
const SHELL_ROOT: &str = "AGENT_LINK_CONFIG_TEST_SHELL_ROOT";

/// An engine without its own shell runs its process's `SHELL`, whose startup files can
/// give the agent other credentials. So engines whose processes have other shells never
/// share a list. Each engine runs itself again with its own `SHELL`, and starts from the
/// row that the last one saved.
#[test]
fn engines_with_other_default_shells_never_share_a_model_list() {
    let row = |root: &Path| root.join("row.json");
    if let Some(root) = std::env::var_os(SHELL_ROOT) {
        let root = Path::new(&root);
        let mut p = Programs::new();
        let it = p.settings.instances.get_mut(&id("opencode")).unwrap();
        it.enabled = true;
        it.program = Some(root.join("stub-agent").to_str().unwrap().into());
        p.save(1);
        if let Ok(saved) = fs::read_to_string(row(root)) {
            let saved = serde_json::from_str(&saved).unwrap();
            p.repo.put_models(&id("opencode"), Some(saved));
        }
        let mut ctx = LaunchContext::new(root);
        assert_eq!(ctx.shell, None);
        ctx.env.inherit = false;
        ctx.env
            .set("HOME", root)
            .set("PATH", "/usr/bin:/bin")
            .set("CALLS", root.join("calls"));
        let c = StatusCoordinator::new(p.store.clone(), ctx, Instant::now, |_| {}).unwrap();
        c.start().unwrap();
        c.wait_idle(WAIT).unwrap();
        let saved = p.repo.load_model_cache(&id("opencode")).unwrap().unwrap();
        fs::write(row(root), serde_json::to_string(&saved).unwrap()).unwrap();
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    executable(
        &path.join("stub-agent"),
        r#"#!/bin/sh
echo "$1" >> "$CALLS"
case $1 in
--version) echo 'opencode v2.4.2';;
models) echo "fixture/${OPENAI_API_KEY:-none}";;
esac
"#,
    );
    fs::write(path.join("calls"), "").unwrap();
    for (shell, key) in [("first-sh", "one"), ("second-sh", "two")] {
        let body = format!(
            "#!/bin/sh\nexport OPENAI_API_KEY={key}\nfor line do :; done\nexec /bin/sh -c \"$line\"\n"
        );
        executable(&path.join(shell), &body);
    }
    let engine = |shell: &str| {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "production::engines_with_other_default_shells_never_share_a_model_list",
            ])
            .env(SHELL_ROOT, path)
            .env("SHELL", path.join(shell))
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&output.stdout);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{shown}{errors}");
        assert!(shown.contains("1 passed"), "{shown}");
        let saved: StoredModelCache =
            serde_json::from_str(&fs::read_to_string(row(path)).unwrap()).unwrap();
        saved.result.unwrap().models[0].id.clone()
    };
    assert_eq!(engine("first-sh"), "fixture/one");
    // The same shell reuses the list, and another one never does.
    assert_eq!(engine("first-sh"), "fixture/one");
    assert_eq!(engine("second-sh"), "fixture/two");
    let calls = fs::read_to_string(path.join("calls")).unwrap();
    let calls: Vec<_> = calls.lines().collect();
    let expected = ["--version", "models", "--version", "--version", "models"];
    assert_eq!(calls, expected);
}

#[test]
fn queued_extra_account_lookup_keeps_its_admitting_version_after_discovery_fails() {
    let mut p = Programs::new();
    let extra = id("robot_0123456789abcdef");
    let folder = p.root.path().join("account");
    fs::create_dir(&folder).unwrap();
    let mut it = p.settings.instances[&id("robot")].clone();
    it.enabled = true;
    it.config_dir = Some(folder.to_str().unwrap().into());
    p.settings.instances.insert(extra.clone(), it);
    p.save(1);
    let (tx, calls) = mpsc::channel();
    let (notify, notices) = mpsc::channel();
    let c = StatusCoordinator::with_runner(
        p.store.clone(),
        Arc::new(Runner(tx)),
        Instant::now,
        move |n| {
            notify.send(n).unwrap();
        },
    )
    .unwrap();
    let check = |version_only, evidence| {
        let Call::Status(which, only_version, reply) = calls.recv_timeout(WAIT).unwrap() else {
            panic!("expected status")
        };
        assert_eq!((&which, only_version), (&extra, version_only));
        reply.send(evidence).unwrap();
    };
    let status_notice = || {
        assert_eq!(
            notices.recv_timeout(WAIT).unwrap(),
            CheckChange::Status(extra.clone())
        )
    };
    c.start().unwrap();
    check(true, available());
    check(false, available());
    status_notice();
    let old = other_models(&calls);
    p.settings.instances.get_mut(&extra).unwrap().display_name = Some("new name".into());
    p.save(2);
    c.settings_changed().unwrap();
    check(false, available());
    status_notice();
    c.refresh(&extra).unwrap();
    check(
        false,
        CheckEvidence {
            program: ProgramState::LookupFailed,
            ..Default::default()
        },
    );
    status_notice();
    old.send(Err(ModelProbeError::Failed)).unwrap();
    other_models(&calls)
        .send(Err(ModelProbeError::NoModels))
        .unwrap();
    c.wait_idle(WAIT).unwrap();
    let row = p.repo.load_model_cache(&extra).unwrap().unwrap();
    assert_eq!(
        (row.revision, row.result),
        (2, Err(ModelProbeError::NoModels))
    );
}

/// An extra account's check can have two steps. If it's withdrawn during the first, it must
/// not read the settings before the second.
#[test]
fn a_check_withdrawn_between_its_steps_restarts_nothing() {
    let mut p = Programs::new();
    let extra = id("robot_0123456789abcdef");
    let folder = p.root.path().join("account");
    fs::create_dir(&folder).unwrap();
    let mut it = p.settings.instances[&id("robot")].clone();
    it.enabled = true;
    it.config_dir = Some(folder.to_str().unwrap().into());
    p.settings.instances.insert(extra.clone(), it);
    p.save(1);
    let (tx, calls) = mpsc::channel();
    let runner = Arc::new(Runner(tx));
    let c = StatusCoordinator::with_runner(p.store.clone(), runner, Instant::now, |_| {}).unwrap();
    c.refresh(&extra).unwrap();
    let first_step = || {
        let Call::Status(which, true, reply) = calls.recv_timeout(WAIT).unwrap() else {
            panic!("expected a version check")
        };
        assert_eq!(which, extra);
        reply
    };
    let reply = first_step();
    p.repo.next_load(Some(RepositoryError::Unavailable));
    assert_eq!(c.settings_changed(), Err(CheckFailure::Settings));
    reply.send(available()).unwrap();
    c.wait_idle(WAIT).unwrap();
    assert!(calls.try_recv().is_err(), "it was restarted");
    c.settings_changed().unwrap();
    drop(first_step());
    c.shutdown();
}

/// It runs the driver's default program, never the instance's own, and like a new account,
/// without the engine's keys, routing or login-storage variables. Only `--version` runs.
#[test]
fn a_new_accounts_version_check_runs_the_default_program_without_inherited_keys() {
    let mut p = Programs::new();
    p.program("claude", "#!/bin/sh\necho main-program >> \"$CALLS\"\n");
    p.save(1);
    let path = p.root.path();
    let bin = path.join("bin");
    fs::create_dir(&bin).unwrap();
    executable(
        &bin.join("claude"),
        r#"#!/bin/sh
echo "$* key=${ANTHROPIC_API_KEY:-} url=${ANTHROPIC_BASE_URL:-} store=${ANTHROPIC_CONFIG_DIR:-}" >> "$CALLS"
[ "$1" = --version ] && echo "2.1.332 (Claude Code)"
"#,
    );
    let mut ctx = LaunchContext::new(path);
    ctx.shell = Some("/bin/sh".into());
    ctx.env.inherit = false;
    ctx.env
        .set("HOME", path)
        .set("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .set("CALLS", path.join("calls"))
        .set("ANTHROPIC_API_KEY", "main-key")
        .set("ANTHROPIC_BASE_URL", "https://main.invalid")
        .set("ANTHROPIC_CONFIG_DIR", path.join("main"));
    let c = StatusCoordinator::new(p.store.clone(), ctx, Instant::now, |_| {}).unwrap();
    assert_eq!(
        c.new_account_version("claude", WAIT),
        Ok(Some("2.1.332".into()))
    );
    // A new check each time, never an earlier result.
    assert_eq!(
        c.new_account_version("claude", WAIT),
        Ok(Some("2.1.332".into()))
    );
    assert_eq!(p.calls(), ["--version key= url= store="; 2]);
    assert_eq!(c.new_account_version("unknown", WAIT), Ok(None));
}

/// `robot`'s profile has no launchers, so like its launches, the check runs its ID.
#[test]
fn a_new_accounts_version_check_finds_a_driver_without_launchers_by_its_id() {
    let p = Programs::new();
    let path = p.root.path();
    let bin = path.join("bin");
    fs::create_dir(&bin).unwrap();
    executable(
        &bin.join("robot"),
        "#!/bin/sh\necho \"$*\" >> \"$CALLS\"\n[ \"$1\" = --version ] && echo \"robot 2.1.0\"\n",
    );
    let mut ctx = LaunchContext::new(path);
    ctx.shell = Some("/bin/sh".into());
    ctx.env.inherit = false;
    ctx.env
        .set("HOME", path)
        .set("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .set("CALLS", path.join("calls"));
    let c = StatusCoordinator::new(p.store.clone(), ctx, Instant::now, |_| {}).unwrap();
    assert_eq!(
        c.new_account_version("robot", WAIT),
        Ok(Some("2.1.0".into()))
    );
    assert_eq!(p.calls(), ["--version"]);
}
