//! `probe_profile_detailed`: one lookup result and one instance's environment. Real login
//! shells (every installed Bash, Zsh and Fish) with isolated homes run stub programs, never a
//! real agent. **All login output holds made-up secrets**, and [`check`] looks for them
//! everywhere after each run.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_link::agent::{
    AgentProfile, Dialog, LoginCheck, ProfileRegistry, SignInMarker, SignInMethod,
};
use agent_link::env::EnvPolicy;
use agent_link::final_env::EnvNameError;
use agent_link::probe::*;
use agent_link::program::{ProgramError, ProgramOptions, ResolvedProgram, find_program};
use serde_json::{Value, json};

use super::common::startup::{
    Home, Process, SYSTEM_PATH, Shell, installed, login_shells, processes, wait_for, write_exec,
};
use super::common::{deadline, fake_agent_path, logger};
use super::{WAIT, result};

/// In every login output. None of them may be shown or kept.
const SECRETS: [&str; 5] = [
    "person@example.com",
    "Example Organisation",
    "example-max-plan",
    "sk-example-0123456789",
    "s3cret",
];

/// What a CLI can print besides its answer, as shell lines.
fn print_secrets() -> String {
    let secrets = SECRETS.join(" ");
    format!("echo 'note: {secrets}'\necho 'warning: {secrets}' >&2\n")
}

fn profile(id: &str) -> std::sync::Arc<dyn AgentProfile> {
    ProfileRegistry::builtin().get(id).expect(id)
}

/// Runs the check, and looks for the secrets in everything it returns or logs.
fn check(profile: &dyn AgentProfile, target: &ProbeTarget, options: &ProbeOptions) -> ProbeReport {
    logger::install();
    let report = probe_profile_detailed(profile, target, options);
    let mut shown = logger::lines();
    shown.extend([format!("{report:?}"), format!("{report:#?}")]);
    shown.extend([format!("{target:?}"), format!("{options:?}")]);
    shown.extend(report.lookup_error.as_ref().map(ToString::to_string));
    shown.extend(report.version_output.clone());
    #[cfg(feature = "serde")]
    shown.extend([
        serde_json::to_string(&report.result).unwrap(),
        serde_json::to_string(&report.readiness).unwrap(),
        serde_json::to_string(&report.sign_in_method).unwrap(),
    ]);
    for text in shown {
        for secret in SECRETS {
            assert!(!text.contains(secret), "{secret} is in {text}");
        }
    }
    report
}

/// Without what an interactive shell adds: Homebrew's Bash warns about job control.
fn version_line(report: &ProbeReport) -> Option<&str> {
    report.version_output.as_deref()?.lines().next()
}

fn answer(report: &ProbeReport) -> (Option<bool>, SignInMethod) {
    (report.result.signed_in, report.sign_in_method)
}

fn direct(home: &Home) -> ProbeOptions {
    let mut options = ProbeOptions::default();
    options.mode = ProbeMode::Direct;
    options.cwd = Some(home.dir().to_path_buf());
    options.timeout = WAIT;
    options
}

fn through(shell: &Shell, home: &Home) -> ProbeOptions {
    let mut options = direct(home);
    options.mode = ProbeMode::LoginShell;
    options.shell = Some(shell.path.clone());
    options
}

/// The lookup that goes with the check: the same environment, folder and shell.
fn find(
    program: &str,
    env: &EnvPolicy,
    options: &ProbeOptions,
) -> Result<ResolvedProgram, ProgramError> {
    let mut lookup = ProgramOptions::default();
    lookup.timeout = WAIT;
    lookup.shell.clone_from(&options.shell);
    lookup.cwd.clone_from(&options.cwd);
    find_program(&[program], env, &lookup)
}

/// A stub in a folder of its own, and an environment whose `PATH` finds it.
fn agent(home: &Home, body: &str) -> (PathBuf, EnvPolicy) {
    let tools = home.path("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let program = tools.join("stub-agent");
    write_exec(&program, body);
    (program, env(home))
}

fn env(home: &Home) -> EnvPolicy {
    let mut env = home.env();
    let tools = home.path("tools");
    env.set("PATH", format!("{}:{SYSTEM_PATH}", tools.display()));
    env
}

fn target(home: &Home, env: EnvPolicy) -> ProbeTarget {
    // The lookup only needs a shell, so any of them will do for a direct check.
    let shell = &installed(&["bash", "zsh"])[0];
    let found = find("stub-agent", &env, &through(shell, home)).expect("the stub");
    ProbeTarget::new(Ok(found), env)
}

/// Runs login checks directly. They share one lookup, because each one starts a shell.
struct Login {
    home: Home,
    target: ProbeTarget,
}

impl Login {
    fn new() -> Self {
        let home = Home::new();
        let body = "[ \"$1\" = --version ] && echo 1.2.3 && exit 0\n. ./login.sh";
        let (_, env) = agent(&home, body);
        let target = target(&home, env);
        Self { home, target }
    }

    /// What the check says if the stub runs `body` for it.
    fn check(&self, id: &str, body: &str) -> (Option<bool>, SignInMethod) {
        std::fs::write(self.home.path("login.sh"), body).unwrap();
        let report = check(&*profile(id), &self.target, &direct(&self.home));
        assert_eq!(report.readiness, RuntimeReadiness::Available, "{body}");
        assert_eq!(report.observations.len(), 2, "{body}");
        answer(&report)
    }
}

fn sample(name: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sign-in");
    std::fs::read_to_string(dir.join(name)).expect(name)
}

/// Claude's recorded status, changed by `edit`, with account details added.
fn claude_status(edit: impl FnOnce(&mut Value)) -> Value {
    let mut status: Value = serde_json::from_str(&sample("claude-2.1.332.json")).unwrap();
    let [email, organisation, plan, key, text] = SECRETS;
    status["email"] = json!(email);
    status["orgName"] = json!(organisation);
    status["subscriptionType"] = json!(plan);
    status["nested"] = json!({"authMethod": key, "list": [text, {"loggedIn": null}]});
    edit(&mut status);
    status
}

/// Lines that print `text` exactly, with no newline added.
fn print_to(stream: u8, text: &str) -> String {
    let text = text.replace('\'', r"'\''");
    format!("printf '%s' '{text}' >&{stream}\n")
}

#[test]
fn every_recorded_type_is_reported() {
    let login = Login::new();
    let status = claude_status(|_| ());
    for text in [
        status.to_string(),
        serde_json::to_string_pretty(&status).unwrap() + "\n",
    ] {
        let body = print_to(1, &text) + &print_to(2, &SECRETS.join("\n"));
        assert_eq!(
            login.check("claude", &body),
            (Some(true), SignInMethod::ClaudeAi)
        );
    }
    let line = sample("codex-0.172.0.txt");
    let body = print_secrets() + &print_to(2, &line) + &print_secrets();
    assert_eq!(
        login.check("codex", &body),
        (Some(true), SignInMethod::ChatGpt)
    );
    let body = print_to(2, &line.replace('\n', "\r\n"));
    assert_eq!(
        login.check("codex", &body),
        (Some(true), SignInMethod::ChatGpt)
    );
}

/// The other texts come from the CLIs' sources. They haven't been confirmed, so they're
/// unknown too.
#[test]
fn every_other_type_is_unknown_and_still_signed_in() {
    let login = Login::new();
    let unknown = (Some(true), SignInMethod::Unknown);
    for method in [
        "api_key",
        "api_key_helper",
        "oauth_token",
        "third_party",
        "none",
        "Claude.ai",
        "claude.ai ",
        "chatgpt",
        "",
        SECRETS[1],
    ] {
        let status = claude_status(|status| status["authMethod"] = json!(method));
        let body = print_to(1, &status.to_string());
        assert_eq!(login.check("claude", &body), unknown, "{method}");
    }
    for (name, value) in [
        ("authMethod", json!(["claude.ai"])),
        ("authMethod", json!(null)),
        ("loggedIn", json!("true")),
        ("loggedIn", json!(false)),
    ] {
        let status = claude_status(|status| status[name] = value.clone());
        let body = print_to(1, &status.to_string());
        assert_eq!(login.check("claude", &body), unknown, "{name}: {value}");
    }
    let recorded = sample("claude-2.1.332.json");
    for body in [
        // The wrong stream, the other CLI's text, or text that isn't JSON.
        print_to(2, &recorded),
        print_to(1, &sample("codex-0.172.0.txt")),
        print_to(1, "\"authMethod\": \"claude.ai\", \"loggedIn\": true\n"),
        print_to(1, &format!("[{recorded}]")),
        // Both fields, in an object that isn't valid JSON.
        print_to(1, &recorded.replacen('{', "{\"other\":broken,", 1)),
        print_to(1, &recorded.replacen('{', "{\"other\":[1,],", 1)),
        String::new(),
    ] {
        let body = body + &print_to(2, &SECRETS.join("\n"));
        assert_eq!(login.check("claude", &body), unknown, "{body}");
    }

    for line in [
        "Logged in using access token",
        "Logged in using personal access token",
        "Logged in using Amazon Bedrock API key",
        "Logged in using Amazon Bedrock AWS access keys",
        "Logged in using workload identity",
        "API key configured - sk-example-0123456789",
        "Logged in using ChatGPT (person@example.com)",
        " Logged in using ChatGPT",
        "Logged in using ChatGPT ",
        "logged in using chatgpt",
        "Logged in using Example Organisation",
        "s3cret",
    ] {
        let body = print_to(2, &format!("{line}\n"));
        assert_eq!(login.check("codex", &body), unknown, "{line}");
    }
    let body = print_to(1, &sample("codex-0.172.0.txt"));
    assert_eq!(login.check("codex", &body), unknown, "the wrong stream");
}

#[test]
fn only_a_known_answer_means_signed_out() {
    let login = Login::new();
    let status = claude_status(|status| {
        status["loggedIn"] = json!(false);
        status["authMethod"] = json!("none");
    });
    let signed_out = (Some(false), SignInMethod::Unknown);
    let body = print_to(1, &status.to_string()) + "exit 1";
    assert_eq!(login.check("claude", &body), signed_out);
    let body = print_secrets() + "echo 'Not logged in' >&2\nexit 1";
    assert_eq!(login.check("codex", &body), signed_out);

    // A recorded type doesn't count if the check fails.
    let unknown = (None, SignInMethod::Unknown);
    let status = claude_status(|_| ()).to_string();
    for (id, text) in [
        ("claude", "error: unknown command 'auth'".to_owned()),
        ("claude", status),
        ("codex", "error: unrecognized subcommand 'status'".into()),
        ("codex", sample("codex-0.172.0.txt")),
    ] {
        for code in [1, 2, 127] {
            let body = print_to(1, &text) + &print_to(2, &text) + &print_secrets();
            let body = format!("{body}exit {code}");
            assert_eq!(login.check(id, &body), unknown, "{id} {code}: {text}");
        }
    }
    // Pi has no login check, so it's never asked.
    let home = Home::new();
    let (_, env) = agent(&home, "echo \"$*\" >> asked\necho 1.2.3");
    let report = check(&*profile("pi"), &target(&home, env), &direct(&home));
    assert_eq!(report.result, result(true, None));
    let asked = std::fs::read_to_string(home.path("asked")).unwrap();
    assert_eq!(asked, "--version\n");
}

#[test]
fn partial_or_oversized_output_is_never_an_answer() {
    let login = Login::new();
    let filler = format!("{}\n", SECRETS.join(" ")).repeat(200);
    assert!(filler.len() > 8 * 1024);
    let claude = claude_status(|_| ()).to_string();
    let end = claude.len() - 1;
    let codex = sample("codex-0.172.0.txt");
    let signed_in = (Some(true), SignInMethod::Unknown);
    let unknown = (None, SignInMethod::Unknown);
    for (id, stdout, stderr, code, expected) in [
        // The exit code still says signed in, but a cut-off type doesn't count.
        ("claude", &claude[..end], "", 0, signed_in),
        ("claude", &claude[..end / 2], "", 0, signed_in),
        ("codex", "", codex.trim_end(), 0, signed_in),
        ("codex", "", "Logged in using Chat", 0, signed_in),
        // If output was dropped, even the exit code doesn't count.
        ("claude", &format!("{claude}\n{filler}"), "", 0, unknown),
        ("claude", &format!("{filler}\n{claude}"), "", 0, unknown),
        ("claude", &claude, &filler, 0, unknown),
        ("codex", &filler, &codex, 0, unknown),
        ("codex", "", &format!("{codex}{filler}"), 0, unknown),
        ("claude", "{\"loggedIn\": fal", "", 1, unknown),
        ("codex", "", "Not logged i", 1, unknown),
        ("codex", "", &format!("Not logged in\n{filler}"), 1, unknown),
    ] {
        let body = print_to(1, stdout) + &print_to(2, stderr);
        let body = format!("{body}exit {code}");
        assert_eq!(login.check(id, &body), expected, "{id}: {stdout:.40}");
    }
    // Text that isn't UTF-8.
    for (text, code) in [(&*codex, 0), ("Not logged in\n", 1)] {
        let body = print_to(2, text) + "printf '\\377' >&2\n" + &print_secrets();
        let body = format!("{body}exit {code}");
        assert_eq!(login.check("codex", &body), unknown, "{text}");
    }
}

/// Startup files print before the agent. Text that the version check printed too isn't the
/// login check's answer.
#[test]
fn startup_output_never_answers_a_login_check() {
    let claude = claude_status(|_| ()).to_string();
    let chatgpt = sample("codex-0.172.0.txt");
    let chatgpt = chatgpt.trim_end();
    for shell in login_shells() {
        let home = Home::new();
        let case_on = |streams: &[&str], id: &str, startup: &[&str], body: &str| {
            let mut script = String::new();
            for line in startup {
                let line = shell.word(line);
                for stream in streams {
                    script += &format!("echo {line} {stream}\n");
                }
            }
            home.startup(&shell, &script);
            let (_, env) = agent(
                &home,
                &format!("[ \"$1\" = --version ] && echo 1.2.3 && exit 0\n{body}"),
            );
            let report = check(&*profile(id), &target(&home, env), &through(&shell, &home));
            assert_eq!(report.readiness, RuntimeReadiness::Available, "{body}");
            answer(&report)
        };
        let case =
            |id: &str, startup: &[&str], body: &str| case_on(&[">&1", ">&2"], id, startup, body);
        let name = &shell.path;
        let hosts = "You are not logged into any GitHub hosts.";
        let failed = (None, SignInMethod::Unknown);
        let unsupported = "echo 'error: unrecognized subcommand' >&2\nexit 2";
        assert_eq!(case("codex", &[hosts], unsupported), failed, "{name}");
        for stream in [">&1", ">&2"] {
            let answer = case_on(&[stream], "codex", &[hosts], unsupported);
            assert_eq!(answer, failed, "{name} {stream}");
        }
        let status = "{\"loggedIn\": false}";
        assert_eq!(case("claude", &[status], unsupported), failed, "{name}");
        let key = "echo 'API key configured - sk-example-0123456789' >&2";
        let unknown = (Some(true), SignInMethod::Unknown);
        assert_eq!(case("codex", &[chatgpt], key), unknown, "{name}");
        let recorded = "{\"loggedIn\": true, \"authMethod\": \"claude.ai\"}";
        assert_eq!(case("claude", &[recorded], "exit 0"), unknown, "{name}");

        // Other startup output doesn't hide the answer.
        let noise = ["Welcome", "{", "{ \"a\": 1 }", "}"];
        let body = print_to(1, &claude);
        let known = (Some(true), SignInMethod::ClaudeAi);
        assert_eq!(case("claude", &noise, &body), known, "{name}");
        let body = format!("echo '{chatgpt}' >&2");
        let known = (Some(true), SignInMethod::ChatGpt);
        assert_eq!(case("codex", &noise, &body), known, "{name}");
        let body = "echo 'Not logged in' >&2\nexit 1";
        let out = (Some(false), SignInMethod::Unknown);
        assert_eq!(case("codex", &noise, body), out, "{name}");
    }
}

#[test]
fn a_missing_program_is_missing_with_every_shell_and_mode() {
    for shell in login_shells() {
        let home = Home::new();
        home.startup(&shell, "alias stub-agent=true\n");
        let env = env(&home);
        let absolute = home.path("tools/stub-agent");
        for program in ["stub-agent", absolute.to_str().unwrap()] {
            for options in [through(&shell, &home), direct(&home)] {
                let found = find(program, &env, &through(&shell, &home));
                assert_eq!(found, Err(ProgramError::NotFound), "{}", shell.path);
                let target = ProbeTarget::new(found, env.clone());
                let report = check(&*profile("codex"), &target, &options);
                assert_eq!(report.readiness, RuntimeReadiness::Missing);
                assert_eq!(report.lookup_error, Some(ProgramError::NotFound));
                assert_eq!(report.result, result(false, None));
                assert_eq!(report.sign_in_method, SignInMethod::Unknown);
                assert!(report.observations.is_empty(), "nothing was run");
                assert_eq!(report.mode, options.mode);
            }
        }
    }
}

#[test]
fn other_lookup_failures_are_never_missing() {
    let home = Home::new();
    let shell = &login_shells()[0];
    let bin = home.path("home/bin");
    std::fs::create_dir(&bin).unwrap();
    write_exec(&bin.join("stub-agent"), "echo ran > ran");
    let mut tilde = home.env();
    tilde.set("PATH", "~/bin");
    let found = find("stub-agent", &tilde, &through(shell, &home));
    assert_eq!(found, Err(ProgramError::TildeInPath));
    let mut no_shell = through(shell, &home);
    no_shell.shell = Some("/nonexistent/zsh".into());
    let not_started = find("stub-agent", &tilde, &no_shell);
    assert_eq!(
        not_started,
        Err(ProgramError::Io(std::io::ErrorKind::NotFound))
    );
    let mut errors = vec![found.unwrap_err(), not_started.unwrap_err()];
    errors.extend([
        ProgramError::InvalidInput("the shell is empty".into()),
        ProgramError::Io(std::io::ErrorKind::PermissionDenied),
        ProgramError::TimedOut,
        ProgramError::ShellFailed { code: Some(127) },
        ProgramError::ShellFailed { code: None },
        ProgramError::OutputTooLarge,
        ProgramError::NoPath,
        ProgramError::NoResult,
        ProgramError::InvalidResult,
    ]);
    for error in errors {
        for options in [through(shell, &home), direct(&home)] {
            let target = ProbeTarget::new(Err(error.clone()), tilde.clone());
            let report = check(&*profile("codex"), &target, &options);
            assert_eq!(report.readiness, RuntimeReadiness::Unknown, "{error}");
            assert_eq!(report.lookup_error.as_ref(), Some(&error));
            assert_eq!(report.result, result(false, None), "{error}");
            assert!(report.observations.is_empty(), "{error}");
        }
    }
    assert!(!home.path("ran").exists(), "nothing was started");
}

#[test]
fn both_checks_get_the_same_program_and_final_environment() {
    for shell in login_shells() {
        let home = Home::new();
        let [version, login] = ["--version", "login"].map(|arg| home.separate_reports(arg));
        std::fs::create_dir(home.path("tools")).unwrap();
        let program = home.path("tools/stub-agent");
        symlink(fake_agent_path(), &program).unwrap();
        // Startup files prefer another program with the same name, and change the rest.
        std::fs::create_dir(home.path("other")).unwrap();
        let other = home.path("other/stub-agent");
        write_exec(&other, "exit 9");
        let word = shell.word(other.to_str().unwrap());
        let mut script = match shell.name {
            "fish" => format!("alias stub-agent {word}\n"),
            _ => format!("alias stub-agent={word}\nfunction stub-agent {{ {word}; }}\n"),
        };
        let path = format!("{}:{SYSTEM_PATH}", home.path("other").display());
        script += &shell.export("PATH", &path);
        for name in [
            "AGENT_CONFIG_DIR",
            "REMOVED_KEY",
            "INHERITED_KEY",
            "KEPT_KEY",
        ] {
            script += &shell.export(name, "from the startup file");
        }
        script += &shell.export("OTHER_VALUE", "kept");
        home.startup(&shell, &script);

        let mut env = env(&home);
        env.path_prepend = vec![home.path("first")];
        env.set("AGENT_CONFIG_DIR", "/accounts/it's \"one\" $HOME\nand more")
            .set("KEPT_KEY", "configured, so it's kept")
            .set("REMOVED_KEY", "s3cret")
            .remove("REMOVED_KEY");
        let found = find("stub-agent", &env, &through(&shell, &home)).unwrap();
        assert_eq!(found.program, program);
        let path = found.path.to_str().unwrap().to_owned();
        assert!(path.starts_with(home.path("first").to_str().unwrap()));
        let target =
            ProbeTarget::new(Ok(found), env).without_inherited(["INHERITED_KEY", "KEPT_KEY"]);

        for options in [through(&shell, &home), direct(&home)] {
            let what = format!("{} {:?}", shell.path, options.mode);
            let report = check(&*profile("codex"), &target, &options);
            assert_eq!(report.result, result(true, Some(true)), "{what}");
            assert_eq!(report.readiness, RuntimeReadiness::Available, "{what}");
            assert_eq!(report.sign_in_method, SignInMethod::ChatGpt, "{what}");
            assert_eq!(version_line(&report), Some("fake-agent 1.2.3"), "{what}");
            assert_eq!(report.lookup_error, None);
            let is_login_shell = options.mode == ProbeMode::LoginShell;
            assert_eq!(report.shell, options.shell.filter(|_| is_login_shell));
            // They can still change the working folder, for example.
            assert_eq!(
                report.diagnostics,
                if is_login_shell {
                    vec![ContextDiagnostic::ShellMayOverrideContext]
                } else {
                    vec![]
                },
                "{what}"
            );
            let operations: Vec<_> = report.observations.iter().map(|o| o.operation).collect();
            let expected = [ProbeOperation::Version, ProbeOperation::LoginStatus];
            assert_eq!(operations, expected, "{what}");
            for observation in &report.observations {
                assert_eq!(observation.executable.as_ref(), Some(&program), "{what}");
                assert_eq!(Path::new(&observation.launcher), program, "{what}");
            }

            let [version, login] = [&version, &login].map(|dir| home.report_in(dir));
            let name = program.to_str().unwrap();
            assert_eq!(version.args, [name, "--version"], "{what}");
            assert_eq!(login.args, [name, "login", "status"], "{what}");
            assert_eq!(version.vars, login.vars, "{what}");
            assert_eq!(version.var("PATH"), Some(&*path), "{what}");
            assert_eq!(
                version.var("AGENT_CONFIG_DIR"),
                Some("/accounts/it's \"one\" $HOME\nand more"),
                "{what}"
            );
            let kept = version.var("KEPT_KEY");
            assert_eq!(kept, Some("configured, so it's kept"), "{what}");
            assert_eq!(version.var("REMOVED_KEY"), None, "{what}");
            assert_eq!(version.var("INHERITED_KEY"), None, "{what}");
            let startup = is_login_shell.then_some("kept");
            assert_eq!(version.var("OTHER_VALUE"), startup, "{what}");
            let private = |name: &&String| name.starts_with("AGENT_LINK");
            assert_eq!(version.vars.keys().find(private), None, "{what}");
            for report in [version, login] {
                let ids = (report.group, report.session);
                assert_eq!(ids, (report.pid, report.pid), "{what}");
            }
        }
    }
}

/// The same rule as the grouped checks, applied before the final step.
#[test]
fn checks_turn_off_updates_unless_the_policy_decides() {
    const NAME: &str = "AGY_CLI_DISABLE_AUTO_UPDATE";
    for shell in login_shells() {
        let home = Home::new();
        home.startup(&shell, &shell.export(NAME, "from the startup file"));
        let (_, plain) = agent(&home, &format!("echo \"${{{NAME}-unset}}\""));
        let mut set = plain.clone();
        set.set(NAME, "false");
        let mut removed = plain.clone();
        removed.remove(NAME);
        for (env, expected) in [(plain, "true"), (set, "false"), (removed, "unset")] {
            for options in [through(&shell, &home), direct(&home)] {
                let target = target(&home, env.clone());
                let report = check(&*profile("antigravity"), &target, &options);
                let what = format!("{} {:?}", shell.path, options.mode);
                assert_eq!(version_line(&report), Some(expected), "{what}");
                assert_eq!(report.result, result(true, None), "{what}");
            }
        }
    }
}

#[test]
fn a_version_only_check_never_asks_about_sign_in() {
    let shell = &login_shells()[0];
    let home = Home::new();
    let (program, env) = agent(
        &home,
        &format!("echo \"$*\" >> asked\n{}echo 1.2.3", print_to(2, "")),
    );
    let asked = || {
        let text = std::fs::read_to_string(home.path("asked")).unwrap();
        std::fs::remove_file(home.path("asked")).unwrap();
        text
    };
    for mut options in [through(shell, &home), direct(&home)] {
        let target = target(&home, env.clone());
        let claude = profile("claude");
        check(&*claude, &target, &options);
        assert_eq!(asked(), "--version\nauth status\n", "by default");

        options.version_only = true;
        let report = check(&*claude, &target, &options);
        assert_eq!(asked(), "--version\n");
        assert_eq!(report.result, result(true, None));
        assert_eq!(report.readiness, RuntimeReadiness::Available);
        assert_eq!(report.sign_in_method, SignInMethod::Unknown);
        assert_eq!(version_line(&report), Some("1.2.3"));
        assert_eq!(report.observations.len(), 1);
        assert_eq!(report.observations[0].executable.as_ref(), Some(&program));

        // The grouped checks use the same options.
        let named = Named(Box::leak(Box::new([&*program
            .to_str()
            .unwrap()
            .to_owned()
            .leak()])));
        let reports = probe_agents_detailed(&[std::sync::Arc::new(named)], &env, &options);
        assert_eq!(reports["named"].result, result(true, None));
        assert_eq!(asked(), "--version\n");
    }
}

/// A host profile with its own program, and Claude's check.
struct Named(&'static [&'static str]);

impl AgentProfile for Named {
    fn id(&self) -> &str {
        "named"
    }
    fn dialog(&self, _: &str) -> Option<Dialog> {
        None
    }
    fn input_ready(&self, _: &str) -> bool {
        false
    }
    fn launchers(&self) -> &'static [&'static str] {
        self.0
    }
    fn login_check(&self) -> Option<LoginCheck> {
        profile("claude").login_check()
    }
}

/// A host profile that isn't built in. Its two markers can both match.
struct Host;

impl AgentProfile for Host {
    fn id(&self) -> &str {
        "host"
    }
    fn dialog(&self, _: &str) -> Option<Dialog> {
        None
    }
    fn input_ready(&self, _: &str) -> bool {
        false
    }
    fn login_check(&self) -> Option<LoginCheck> {
        Some(LoginCheck {
            args: &["status"],
            signed_out_marker: "signed out",
        })
    }
    fn sign_in_markers(&self) -> &'static [(SignInMarker, SignInMethod)] {
        &[
            (SignInMarker::StderrLine("one"), SignInMethod::ClaudeAi),
            (SignInMarker::StderrLine("also one"), SignInMethod::ClaudeAi),
            (SignInMarker::StderrLine("two"), SignInMethod::ChatGpt),
        ]
    }
}

/// The operator's program works with a profile that names none.
#[test]
fn a_host_profile_can_have_markers_and_two_types_are_unknown() {
    for (lines, expected) in [
        ("one", SignInMethod::ClaudeAi),
        ("one\\nalso one", SignInMethod::ClaudeAi),
        ("two", SignInMethod::ChatGpt),
        ("one\\ntwo", SignInMethod::Unknown),
        ("three", SignInMethod::Unknown),
    ] {
        let home = Home::new();
        let (_, env) = agent(
            &home,
            &format!("[ \"$1\" = --version ] || printf '{lines}\\n' >&2"),
        );
        let report = check(&Host, &target(&home, env), &direct(&home));
        assert_eq!(answer(&report), (Some(true), expected), "{lines}");
        assert_eq!(report.compatibility, Default::default());
    }
}

/// None of these mean that the program is missing, or that the account is signed out.
#[test]
fn start_failures_are_never_missing() {
    type Break = fn(&Path, &mut ProbeOptions);
    let cases: [(&str, Break); 5] = [
        ("deleted", |program, _| {
            std::fs::remove_file(program).unwrap()
        }),
        ("not executable", |program, _| {
            std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o644)).unwrap();
        }),
        ("no interpreter", |program, _| {
            std::fs::write(program, "#!/nonexistent/interpreter\n").unwrap();
        }),
        ("no folder", |_, options| {
            options.cwd = Some("/nonexistent/folder".into());
        }),
        ("no shell", |_, options| {
            if options.shell.is_some() {
                options.shell = Some("/nonexistent/zsh".into());
            }
        }),
    ];
    for shell in login_shells() {
        for (what, break_it) in cases {
            let home = Home::new();
            for mut options in [through(&shell, &home), direct(&home)] {
                let (program, env) = agent(&home, "echo ran >> ran; exit 3");
                let target = target(&home, env);
                break_it(&program, &mut options);
                let report = check(&*profile("codex"), &target, &options);
                let what = format!("{} {:?}: {what}", shell.path, options.mode);
                assert_eq!(report.readiness, RuntimeReadiness::Unknown, "{what}");
                assert_eq!(report.result, result(false, None), "{what}");
                assert_eq!(report.lookup_error, None, "{what}");
                let [observation] = &report.observations[..] else {
                    panic!("{what}: {report:?}");
                };
                assert_eq!(observation.operation, ProbeOperation::Version);
                assert_eq!(observation.executable.as_ref(), Some(&program));
                match &observation.outcome {
                    ProbeOutcome::IoError(_) => {}
                    ProbeOutcome::Exited { success: false, .. } => {}
                    other => panic!("{what}: {other:?}"),
                }
            }
        }
    }
}

#[test]
fn names_that_cannot_be_used_start_nothing_and_are_never_missing() {
    let shell = &login_shells()[0];
    let home = Home::new();
    let (program, env) = agent(&home, "echo ran > ran");
    let target = || target(&home, env.clone());
    home.startup(shell, "echo started > started\n");
    let _ = std::fs::remove_file(home.path("started"));
    let name = |name: &str| name.to_owned();
    let mut set = target();
    set.env.set("UID", "s3cret");
    let mut removed = target();
    removed.env.remove("SHLVL");
    let listed = || target().without_inherited(["KEY", "KEY"]);
    let assignment = || target().without_inherited(["KEY=pasted value"]);
    let duplicate = EnvNameError::Duplicate { name: name("KEY") };
    let invalid = EnvNameError::Invalid { name: name("KEY") };
    for (target, options, expected) in [
        (
            set,
            through(shell, &home),
            EnvNameError::CannotSet { name: name("UID") },
        ),
        (
            removed,
            through(shell, &home),
            EnvNameError::CannotRemove {
                name: name("SHLVL"),
            },
        ),
        (listed(), through(shell, &home), duplicate.clone()),
        (listed(), direct(&home), duplicate.clone()),
        (
            target()
                .without_inherited(["KEY"])
                .without_inherited(["KEY"]),
            direct(&home),
            duplicate,
        ),
        (assignment(), through(shell, &home), invalid.clone()),
        (assignment(), direct(&home), invalid),
    ] {
        let _ = std::fs::remove_file(home.path("started"));
        let report = check(&*profile("codex"), &target, &options);
        assert_eq!(report.readiness, RuntimeReadiness::Unknown);
        assert_eq!(report.result, result(false, None));
        let [observation] = &report.observations[..] else {
            panic!("{report:?}");
        };
        assert_eq!(
            observation.outcome,
            ProbeOutcome::InvalidEnvironment(expected)
        );
        assert_eq!(observation.executable.as_ref(), Some(&program));
        assert!(!home.path("started").exists(), "the login shell ran");
        assert!(!home.path("ran").exists(), "the program ran");
        let mut shown = logger::lines();
        shown.push(format!("{report:?}"));
        assert!(!shown.iter().any(|text| text.contains("pasted value")));
    }
}

/// A folder in `PATH` can have a name that a login shell's command line can't hold.
#[test]
fn a_path_that_cannot_be_quoted_starts_nothing_and_is_never_missing() {
    let shell = &login_shells()[0];
    let home = Home::new();
    let tools = home.path("too\nls");
    std::fs::create_dir(&tools).unwrap();
    let program = tools.join("stub-agent");
    write_exec(&program, "echo ran >> ran\necho 1.2.3");
    let mut env = home.env();
    env.set("PATH", &tools);
    let found = find("stub-agent", &env, &through(shell, &home));
    assert_eq!(found.as_ref().map(|found| &found.program), Ok(&program));
    let target = ProbeTarget::new(found, env);

    let report = check(&*profile("pi"), &target, &through(shell, &home));
    assert_eq!(report.readiness, RuntimeReadiness::Unknown);
    assert_eq!(report.result, result(false, None));
    assert_eq!(report.observations.len(), 1);
    let observation = &report.observations[0];
    assert_eq!(observation.outcome, ProbeOutcome::InvalidCommand);
    assert_eq!(observation.executable.as_ref(), Some(&program));
    assert!(!home.path("ran").exists());

    let report = check(&*profile("pi"), &target, &direct(&home));
    assert_eq!(report.result, result(true, None), "{report:?}");
}

/// The step fails before the program starts. That's neither missing nor signed out, even if
/// a startup file prints text that looks like an answer.
#[test]
fn a_failed_final_step_starts_nothing() {
    for shell in installed(&["bash", "zsh"]) {
        // The lookup is the first run, and then each check is one.
        for failed_run in [2, 3] {
            let home = Home::new();
            let (_, mut env) = agent(&home, "echo \"$*\" >> asked\necho 1.2.3");
            env.set("FINAL_KEY", "s3cret");
            home.startup(
                &shell,
                &format!(
                    "echo 'You are not logged into any GitHub hosts.' >&2\n\
                     echo run >> runs\n\
                     if [ \"$(/usr/bin/grep -c run runs)\" -eq {failed_run} ]; then\n\
                     name=$(/usr/bin/env | /usr/bin/sed -n \
                     's/^\\(AGENT_LINK_FINAL_[A-Za-z0-9_]*\\)=s3cret$/\\1/p')\n\
                     unset \"$name\"\necho \"$name\" > lost\nfi\n"
                ),
            );
            let options = through(&shell, &home);
            let found = find("stub-agent", &env, &options);
            let target = ProbeTarget::new(found, env);
            let report = check(&*profile("codex"), &target, &options);
            let what = format!("{} {failed_run}", shell.path);
            let lost = std::fs::read_to_string(home.path("lost")).unwrap();
            assert!(lost.starts_with("AGENT_LINK_FINAL_"), "{what}: {lost}");
            let last = report.observations.last().unwrap();
            let outcome = ProbeOutcome::Exited {
                success: false,
                code: Some(1),
            };
            assert_eq!(last.outcome, outcome, "{what}");
            let asked = std::fs::read_to_string(home.path("asked")).unwrap_or_default();
            if failed_run == 2 {
                assert_eq!(report.observations.len(), 1, "{what}");
                assert_eq!(report.readiness, RuntimeReadiness::Unknown, "{what}");
                assert_eq!(report.result, result(false, None), "{what}");
                assert_eq!(asked, "", "{what}");
            } else {
                assert_eq!(report.observations.len(), 2, "{what}");
                assert_eq!(report.readiness, RuntimeReadiness::Available, "{what}");
                assert_eq!(report.result, result(true, None), "{what}");
                assert_eq!(asked, "--version\n", "{what}");
            }
        }
    }
}

/// `pid` no longer names a process.
fn gone(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let gone = unsafe { libc::kill(pid, 0) } != 0;
    gone && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Processes that this test's own scripts started, one PID on each line. It kills any that
/// are left if the test fails.
struct Started(PathBuf);

impl Started {
    fn pids(&self) -> Vec<libc::pid_t> {
        let text = std::fs::read_to_string(&self.0).unwrap_or_default();
        text.lines()
            .filter_map(|pid| pid.trim().parse().ok())
            .filter(|pid| *pid > 1)
            .collect()
    }

    /// Then removes the file, because other processes could get these PIDs.
    fn wait_until_gone(&self, what: &str) -> usize {
        let pids = self.pids();
        let deadline = Instant::now() + WAIT;
        for pid in &pids {
            while !gone(*pid) {
                assert!(Instant::now() < deadline, "{what}: {pid} is still running");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = std::fs::remove_file(&self.0);
        pids.len()
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        for pid in self.pids() {
            // SAFETY: one of this test's own scripts started it.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// Lines that leave a process running, with its PID in `file`.
fn leave_a_process(file: &Path) -> String {
    format!("/bin/sleep 300 &\necho $! >> '{}'\n", file.display())
}

/// Together, they take longer than the limit for one.
#[test]
fn each_check_has_its_own_time_limit() {
    let home = Home::new();
    let (_, env) = agent(&home, "/bin/sleep \"$(/bin/cat seconds)\"");
    let target = target(&home, env);
    let mut options = direct(&home);
    // A busy computer may need the longer ones.
    for (limit, seconds) in [(1500, "1"), (4000, "2.5"), (10_000, "6"), (40_000, "24")] {
        std::fs::write(home.path("seconds"), seconds).unwrap();
        options.timeout = Duration::from_millis(limit);
        let report = check(&*profile("codex"), &target, &options);
        if report.result == result(true, Some(true)) {
            return;
        }
    }
    panic!("the checks share a time limit");
}

#[test]
fn a_timeout_is_never_an_answer_and_cleans_up() {
    let shell = &installed(&["bash", "zsh"])[0];
    let cases: [fn(&Home, &Shell) -> ProbeOptions; 2] =
        [|home, shell| through(shell, home), |home, _| direct(home)];
    for options in cases {
        for hangs in ["--version", "login"] {
            let home = Home::new();
            let started = Started(home.path("pids"));
            let leave = leave_a_process(&started.0);
            let (_, env) = agent(
                &home,
                &format!(
                    "echo \"$*\" >> asked\n[ \"$1\" = {hangs} ] || exit 0\n\
                     echo 'Not logged in' >&2\n{}{leave}wait",
                    print_secrets()
                ),
            );
            let target = target(&home, env);
            let mut options = options(&home, shell);
            let what = format!("{:?} {hangs}", options.mode);
            let is_login = hangs == "login";
            let (readiness, expected) = if is_login {
                (RuntimeReadiness::Available, "--version\nlogin status\n")
            } else {
                (RuntimeReadiness::Unknown, "--version\n")
            };
            // A busy computer may need the longer ones to reach the part that hangs.
            for seconds in [1, 4, 30] {
                let _ = std::fs::remove_file(home.path("asked"));
                options.timeout = Duration::from_secs(seconds);
                let begun = Instant::now();
                let report = check(&*profile("codex"), &target, &options);
                assert!(begun.elapsed() < 2 * options.timeout + WAIT, "{what}");
                let last = report.observations.last().unwrap();
                assert_eq!(last.outcome, ProbeOutcome::TimedOut, "{what}");
                assert_eq!(report.result.signed_in, None, "{what}");
                assert_eq!(report.sign_in_method, SignInMethod::Unknown, "{what}");
                let asked = std::fs::read_to_string(home.path("asked")).unwrap_or_default();
                if asked == expected && !started.pids().is_empty() {
                    assert_eq!(report.readiness, readiness, "{what}");
                    assert_eq!(report.result, result(is_login, None), "{what}");
                    break;
                }
            }
            let asked = std::fs::read_to_string(home.path("asked")).unwrap();
            assert_eq!(asked, expected, "{what}");
            assert!(started.wait_until_gone(&what) > 0, "{what}");
        }
    }
}

/// A process that a startup file or the CLI itself leaves running keeps the output open. A
/// lookup doesn't wait for it, so neither do the checks.
#[test]
fn a_process_left_running_does_not_block_a_check() {
    for shell in installed(&["bash", "zsh"]) {
        let home = Home::new();
        let started = Started(home.path("pids"));
        let leave = leave_a_process(&started.0);
        let body = "[ \"$1\" = --version ] || echo 'Logged in using ChatGPT' >&2\n";
        let signed_in = (Some(true), SignInMethod::ChatGpt);

        home.startup(&shell, &leave);
        let (_, env) = agent(&home, body);
        let found = find("stub-agent", &env, &through(&shell, &home));
        let target = ProbeTarget::new(found, env);
        let report = check(&*profile("codex"), &target, &through(&shell, &home));
        assert_eq!(answer(&report), signed_in, "{}: {report:?}", shell.path);
        // The lookup's process, then one for each check.
        assert_eq!(started.wait_until_gone(&shell.path), 3);

        home.startup(&shell, "");
        agent(&home, &format!("{body}{leave}"));
        for options in [through(&shell, &home), direct(&home)] {
            let report = check(&*profile("codex"), &target, &options);
            assert_eq!(answer(&report), signed_in, "{}: {report:?}", shell.path);
            assert_eq!(started.wait_until_gone(&shell.path), 2);
        }
    }
}

/// If another process is still passing the output on when a check stops reading, the end is
/// lost. A version is then whole or missing, never a part that reads as another version.
#[test]
fn output_that_is_cut_short_never_gives_part_of_a_version() {
    let home = Home::new();
    let started = Started(home.path("pids"));
    let (_, env) = agent(&home, "");
    let target = target(&home, env);
    let mut options = direct(&home);
    options.version_only = true;
    let version = |body: &str| {
        agent(&home, body);
        let report = check(&*profile("codex"), &target, &options);
        assert_eq!(report.readiness, RuntimeReadiness::Available, "{body}");
        assert_eq!(report.result, result(true, None), "{body}");
        let cut_short = report.observations[0].output_cut_short;
        (report.version_output, cut_short)
    };

    // A relay has passed on `12.` of `12.34`, and is killed with the group.
    let pid = format!("echo $! >> '{}'\n", started.0.display());
    for stream in ["", " >&2"] {
        let relay =
            format!("{{ printf 'stub-agent 12.'; /bin/sleep 300; echo 34; }}{stream} &\n{pid}");
        assert_eq!(version(&relay), (None, true), "{stream}");
        assert_eq!(started.wait_until_gone("the relay"), 1);
        // Lines that it did pass on are whole.
        let banner = format!("echo banner{stream}\n{relay}");
        assert_eq!(version(&banner), (Some("banner".into()), true), "{stream}");
        assert_eq!(started.wait_until_gone("the relay"), 1);
    }

    // A process that only keeps the output open looks the same, and loses nothing.
    let leave = leave_a_process(&started.0);
    let whole = Some("stub-agent 12.34".to_owned());
    let kept_open = format!("echo 'stub-agent 12.34'\n{leave}");
    assert_eq!(version(&kept_open), (whole.clone(), true));
    assert_eq!(started.wait_until_gone("the process"), 1);

    // Output that closes by itself is used as it is, with or without a line ending.
    assert_eq!(version("printf 'stub-agent 12.34'"), (whole, false));
}

#[test]
fn a_panicking_profile_is_reported() {
    struct Panics;
    impl AgentProfile for Panics {
        fn id(&self) -> &str {
            "panics"
        }
        fn dialog(&self, _: &str) -> Option<Dialog> {
            None
        }
        fn input_ready(&self, _: &str) -> bool {
            false
        }
        fn login_check(&self) -> Option<LoginCheck> {
            panic!("login_check() broke");
        }
    }
    let home = Home::new();
    let (_, env) = agent(&home, "exit 0");
    let report = check(&Panics, &target(&home, env), &direct(&home));
    assert_eq!(report.readiness, RuntimeReadiness::Unknown);
    assert_eq!(report.result, result(false, None));
    assert_eq!(report.diagnostics, [ContextDiagnostic::ProfilePanicked]);
}

/// The grouped checks report the type too.
#[test]
fn grouped_checks_report_the_type() {
    logger::install();
    let home = Home::new();
    let (_, env) = agent(&home, "");
    let stub = |name: &str, body: String| write_exec(&home.path("tools").join(name), &body);
    stub("claude", print_to(1, &claude_status(|_| ()).to_string()));
    let codex = print_to(2, &sample("codex-0.172.0.txt"));
    stub("codex", format!("[ \"$1\" = --version ] || {codex}"));
    let profiles = [profile("claude"), profile("codex")];
    let reports = probe_agents_detailed(&profiles, &env, &direct(&home));
    assert_eq!(reports["claude"].sign_in_method, SignInMethod::ClaudeAi);
    assert_eq!(reports["codex"].sign_in_method, SignInMethod::ChatGpt);
    for report in reports.values() {
        assert_eq!(report.result, result(true, Some(true)));
        assert_eq!(report.lookup_error, None);
        let shown = format!("{report:?}");
        assert!(!SECRETS.iter().any(|secret| shown.contains(secret)));
    }
}

/// Runs the test `name` again in its own process, with input that stays open. Returns
/// whether this is that process.
fn in_own_process(name: &str) -> bool {
    const CHILD: &str = "AGENT_LINK_TEST_TARGET_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("target::{name}"), "--nocapture"])
        .env(CHILD, "1")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let _open = child.stdin.take();
    let deadline = Instant::now() + 2 * WAIT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("the test process didn't finish");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success(), "{status}");
    false
}

/// A CLI that reads its input gets none, and doesn't wait for the host's.
#[test]
fn checks_get_no_input() {
    if !in_own_process("checks_get_no_input") {
        return;
    }
    let shell = &installed(&["bash", "zsh"])[0];
    let home = Home::new();
    let (_, env) = agent(&home, "/bin/cat\necho 'Logged in using ChatGPT' >&2");
    let target = target(&home, env);
    for mut options in [through(shell, &home), direct(&home)] {
        options.timeout = Duration::from_secs(20);
        let report = check(&*profile("codex"), &target, &options);
        assert_eq!(report.result, result(true, Some(true)), "{report:?}");
    }
}

/// With no configured `PATH`, the lookup's comes from startup files. Nothing else does.
#[test]
fn the_path_always_comes_from_the_lookup() {
    for shell in login_shells() {
        let home = Home::new();
        let version = home.separate_reports("--version");
        std::fs::create_dir(home.path("tools")).unwrap();
        symlink(fake_agent_path(), home.path("tools/stub-agent")).unwrap();
        let path = format!("{}:{SYSTEM_PATH}", home.path("tools").display());
        home.startup(&shell, &shell.export("PATH", &path));
        let mut env = EnvPolicy {
            inherit: false,
            ..EnvPolicy::default()
        };
        env.set("HOME", home.path("home"));
        let found = find("stub-agent", &env, &through(&shell, &home)).unwrap();
        assert_eq!(found.path, *path);
        let target = ProbeTarget::new(Ok(found), env);

        home.startup(&shell, &shell.export("PATH", "/changed:/usr/bin:/bin"));
        for mut options in [through(&shell, &home), direct(&home)] {
            options.version_only = true;
            let report = check(&*profile("codex"), &target, &options);
            let what = format!("{} {:?}", shell.path, options.mode);
            assert_eq!(report.result, result(true, None), "{what}: {report:?}");
            let version = home.report_in(&version);
            assert_eq!(version.var("PATH"), Some(&*path), "{what}");
        }
    }
}

/// They keep their own rules: they wait for the output to close, and text that the version
/// check printed still counts.
#[test]
fn grouped_checks_have_not_changed() {
    let home = Home::new();
    let (_, env) = agent(&home, "");
    let codex = home.path("tools/codex");
    let body = "echo 'Not logged in' >&2\n[ \"$1\" = --version ]";
    write_exec(&codex, body);
    let check = |options: &ProbeOptions| {
        let mut reports = probe_agents_detailed(&[profile("codex")], &env, options);
        reports.remove("codex").unwrap()
    };
    let mut options = direct(&home);
    let report = check(&options);
    assert_eq!(report.result, result(true, Some(false)), "{report:?}");

    let started = Started(home.path("pids"));
    write_exec(&codex, &leave_a_process(&started.0));
    // Any limit will do: the output never closes by itself.
    options.timeout = Duration::from_secs(1);
    let report = check(&options);
    let outcome = &report.observations[0].outcome;
    assert_eq!(*outcome, ProbeOutcome::TimedOut, "{report:?}");
    started.wait_until_gone("grouped");
}

/// With no folder to run in, nothing runs, but a missing program is still missing.
#[test]
fn without_a_working_folder_nothing_runs() {
    if !in_own_process("without_a_working_folder_nothing_runs") {
        return;
    }
    // Only in that process, because it deletes its own working folder.
    let home = Home::new();
    let (_, env) = agent(&home, &format!("echo ran > {}/ran", home.dir().display()));
    let found = target(&home, env.clone());
    let missing = ProbeTarget::new(Err(ProgramError::NotFound), env);
    let folder = home.path("folder");
    std::fs::create_dir(&folder).unwrap();
    std::env::set_current_dir(&folder).unwrap();
    std::fs::remove_dir(&folder).unwrap();
    let mut options = direct(&home);
    for cwd in [None, Some("relative".into())] {
        options.cwd = cwd;
        let report = check(&*profile("codex"), &found, &options);
        assert_eq!(report.readiness, RuntimeReadiness::Untested);
        let expected = [ContextDiagnostic::WorkingDirectoryUnavailable];
        assert_eq!(report.diagnostics, expected);
        assert!(report.observations.is_empty());
        let report = check(&*profile("codex"), &missing, &options);
        assert_eq!(report.readiness, RuntimeReadiness::Missing);
    }
    assert!(!home.path("ran").exists());
}

/// Values reach neither the arguments nor the logs while a check runs.
#[test]
fn values_stay_out_of_the_process_list() {
    for shell in installed(&["bash", "zsh"]) {
        let home = Home::new();
        let [reached, go] = ["reached", "go"].map(|name| home.path(name));
        let (_, mut env) = agent(&home, "echo 1.2.3");
        env.set("FINAL_KEY", "s3cret");
        let mut options = through(&shell, &home);
        options.version_only = true;
        let found = find("stub-agent", &env, &options);
        home.startup(&shell, &shell.pause(&reached, &go));
        let target = ProbeTarget::new(found, env);
        std::thread::scope(|scope| {
            let running = scope.spawn(|| check(&*profile("codex"), &target, &options));
            wait_for(&reached);
            // The login shell is this process's child. Its line names neither the program
            // nor an argument, so only the fixed step shows that it's the check. `ps` can't
            // always read the line, so this can take more than one list.
            let parent = std::process::id();
            let ours = |process: &Process| {
                process.parent == parent && process.line.contains("exec /usr/bin/env ")
            };
            let deadline = deadline();
            let lines = loop {
                let list = processes().into_iter().filter(ours);
                let lines: Vec<_> = list.map(|process| process.line).collect();
                if !lines.is_empty() || Instant::now() >= deadline {
                    break lines;
                }
            };
            std::fs::write(&go, "").unwrap();
            let report = running.join().unwrap();
            assert_eq!(report.result, result(true, None));
            assert!(!lines.is_empty(), "the check wasn't in the list");
            assert!(lines.iter().all(|line| !line.contains("s3cret")));
            assert!(lines.iter().all(|line| !line.contains("stub-agent")));
        });
    }
}
