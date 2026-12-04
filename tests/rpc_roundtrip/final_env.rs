//! The final environment step: real login shells (every installed Bash, Zsh and Fish) with
//! startup files that change the launch's environment. The fake agent reports exactly what
//! its process got.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use agent_link::Error;
use agent_link::env::EnvPolicy;
use agent_link::final_env::{EnvNameError, FinalEnv, check_name};
use agent_link::program::{ProgramOptions, find_program};
use agent_link::rpc::{RpcChild, RpcEvent, RpcSpawn, RpcSpawnSpec, preflight};
use crossbeam_channel::Receiver;

use super::common::startup::{
    Home, Report, SYSTEM_PATH, Shell, installed, login_shells, processes, wait_for, write_exec,
};
use super::common::{isolated_bash, logger};
use super::{deadline, next_event};

/// The final `PATH`. No startup file writes it.
const FINAL_PATH: &str = "/final bin:/usr/bin:/bin";

/// Part of every value that must not be shown.
const SECRET: &str = "s3cret";

fn spec(home: &Home, shell: &str) -> RpcSpawnSpec {
    let mut spec = RpcSpawnSpec::new(home.agent(&["--flag", "two words"]), home.dir());
    spec.shell = Some(shell.to_owned());
    spec.env = home.env();
    spec
}

/// Isolates tests that depend on the exact contents or the order of shell startup.
fn isolated_login(home: &Home, shell: &Shell) -> Shell {
    let path = if shell.name == "bash" {
        isolated_bash(&shell.path, home.dir())
    } else {
        shell.path.clone()
    };
    Shell {
        name: shell.name,
        path,
    }
}

fn with_final(spec: RpcSpawnSpec) -> RpcSpawn {
    RpcSpawn::from(spec).with_final_env(FinalEnv::new(FINAL_PATH))
}

/// What the agent got, or the error output if it never started. Either way, the process
/// is the one that was spawned, in its own group and session.
fn outcome(home: &Home, spawn: impl Into<RpcSpawn>) -> Result<Report, String> {
    let (child, events) = RpcChild::spawn(spawn).expect("spawn");
    outcome_of(home, &child, &events)
}

fn outcome_of(
    home: &Home,
    child: &RpcChild,
    events: &Receiver<RpcEvent>,
) -> Result<Report, String> {
    let report = started(home, child, events)?;
    assert_eq!(report.args[1..], ["--process-peer", "--flag", "two words"]);
    Ok(report)
}

/// [`outcome_of`] with any arguments.
fn started(home: &Home, child: &RpcChild, events: &Receiver<RpcEvent>) -> Result<Report, String> {
    loop {
        match next_event(events, "the agent") {
            RpcEvent::Line { line, .. } if line.ends_with("ready") => break,
            RpcEvent::Line { .. } => {}
            RpcEvent::Exit { stderr_tail, .. } => {
                assert!(
                    !home.reported(),
                    "the agent ran, then exited: {stderr_tail}"
                );
                return Err(stderr_tail);
            }
            other => panic!("{other:?}"),
        }
    }
    let report = home.report();
    assert_eq!(report.pid, child.pid(), "exec keeps the process ID");
    assert_eq!((report.group, report.session), (report.pid, report.pid));
    Ok(report)
}

fn run(home: &Home, spawn: impl Into<RpcSpawn>, what: &str) -> Report {
    outcome(home, spawn).unwrap_or_else(|stderr| panic!("{what}: no agent: {stderr}"))
}

/// What `/bin/sh` can change in these tests, whatever the script does. The module docs
/// list them all.
const CHANGED_BY_SH: [&str; 3] = ["_", "OLDPWD", "PS1"];

/// The other variables that differ.
fn changed(before: &Report, after: &Report) -> BTreeSet<String> {
    let names = before.vars.keys().chain(after.vars.keys());
    names
        .filter(|name| before.vars.get(*name) != after.vars.get(*name))
        .filter(|name| !CHANGED_BY_SH.contains(&name.as_str()))
        .cloned()
        .collect()
}

#[test]
fn startup_files_cannot_undo_removals_or_change_final_values() {
    for shell in login_shells() {
        let home = Home::new();
        let set = [
            ("AGENT_CONFIG_DIR", "/accounts/it's \"one\" $HOME"),
            ("CONFIGURED_KEY", "configured"),
            ("KEPT_KEY", "kept although it's listed"),
            ("CONFIGURED_EMPTY", ""),
            ("LOST_VALUE", "unset by the startup file"),
        ];
        let removed = [
            "REMOVED_KEY",
            "BOTH_KEY",
            "INHERITED_KEY",
            "AGENT_LOGIN_STORAGE",
        ];
        let mut script = String::new();
        for (name, _) in set {
            script += &shell.export(name, "from the startup file");
        }
        for name in removed {
            script += &shell.export(name, "from the startup file");
        }
        for name in ["OPENCODE_PERMISSION", "LAUNCH_VALUE", "TOOL_ENDPOINT"] {
            script += &shell.export(name, "from the startup file");
        }
        script += &shell.unset("LOST_VALUE");
        script += &shell.export("PATH", "/startup/bin:/usr/bin:/bin");
        script += &shell.export("i", "an ordinary name");
        script += &shell.export("OTHER_VALUE", "it's \"kept\" $HOME `x` *");
        home.startup(&shell, &script);

        let mut spec = spec(&home, &shell.path);
        for (name, value) in set {
            spec.env
                .set(name, "replaced by a later one")
                .set(name, value);
        }
        // A removal in the policy still wins over a value.
        spec.env.remove("REMOVED_KEY");
        spec.env.set("BOTH_KEY", "configured").remove("BOTH_KEY");
        spec.env
            .path_prepend
            .push("/already in the final PATH".into());
        spec.launch.env_defaults = vec![
            ("OPENCODE_PERMISSION".into(), r#"{"*":"allow"}"#.into()),
            ("CONFIGURED_KEY".into(), "a default".into()),
        ];
        spec.launch.env = vec![("LAUNCH_VALUE".into(), "from the launch".into())];
        let mut expected: BTreeMap<&str, &str> = set.into();
        expected.insert("OPENCODE_PERMISSION", r#"{"*":"allow"}"#);
        expected.insert("LAUNCH_VALUE", "from the launch");
        expected.insert("PATH", FINAL_PATH);
        #[cfg(feature = "tools")]
        {
            use agent_link::tools::{AgentTools, CliTool, McpBackend};
            let tool = CliTool::new(super::common::fake_agent_path(), "A tool.");
            let tools = AgentTools::new().with_cli(tool);
            let tools = tools.with_env("TOOL_ENDPOINT", "from the tools");
            let launch = tools.configure_rpc(McpBackend::Acp, spec.launch.clone());
            spec.launch = launch.unwrap();
            expected.insert("TOOL_ENDPOINT", "from the tools");
        }

        // The startup file really does win without the step.
        let before = run(&home, spec.clone(), shell.name);
        for name in expected.keys().filter(|name| **name != "LOST_VALUE") {
            let value = before.var(name).unwrap_or_default();
            assert!(value.contains("startup"), "{} {name}={value}", shell.name);
        }
        assert_eq!(before.var("LOST_VALUE"), None);
        for name in removed {
            assert_eq!(before.var(name), Some("from the startup file"), "{name}");
        }

        let final_env = FinalEnv::new(FINAL_PATH)
            .without_inherited(["INHERITED_KEY", "KEPT_KEY"])
            .without_inherited(["AGENT_LOGIN_STORAGE"]);
        let spawn = RpcSpawn::from(spec).with_final_env(final_env);
        let after = run(&home, spawn, shell.name);
        for (name, value) in &expected {
            assert_eq!(after.var(name), Some(*value), "{} {name}", shell.name);
        }
        for name in removed {
            assert_eq!(after.var(name), None, "{} {name}", shell.name);
        }
        assert_eq!(after.var("i"), Some("an ordinary name"));
        assert_eq!(after.var("OTHER_VALUE"), Some("it's \"kept\" $HOME `x` *"));
        // Nothing else changes, and no temporary variable is left.
        let mut allowed: BTreeSet<String> = expected.keys().map(|n| n.to_string()).collect();
        allowed.extend(removed.map(String::from));
        let unexpected: Vec<_> = changed(&before, &after)
            .difference(&allowed)
            .cloned()
            .collect();
        assert_eq!(unexpected, [""; 0], "{}", shell.name);
    }
}

/// The startup file exports every name again, with another value.
#[test]
fn every_value_reaches_the_agent_unchanged() {
    let every_byte: Vec<u8> = (1..=255).collect();
    let values: [&[u8]; 20] = [
        b"",
        b" ",
        b"\n",
        b" two words \n\n",
        b"it's \"quoted\"",
        b"$HOME ${HOME} $(echo no) `echo no` $((1+1))",
        b"; exit 9 # & | < > ( ) { } !",
        b"* ? [a-z] ~ ~/x a=~/x:~",
        b"\\ \\\\ \\n \\",
        b"-n",
        b"--",
        b"=",
        b"a=b",
        b"%s%n",
        b"\x01\x7f\x01",
        b"caf\xc3\xa9 \xe6\x97\xa5\xe6\x9c\xac",
        b"not UTF-8: \xff\xfe \xe3 \x81",
        b"\xe3",
        b"007",
        &every_byte,
    ];
    // Short names that a script could use itself.
    let names = [
        "i", "n", "x", "a", "k", "v", "name", "names", "value", "marker", "final", "found", "path",
        "rest", "temp", "REPLY", "OPTARG", "CDPATH", "FPATH", "HISTFILE",
    ];
    for shell in login_shells() {
        let home = Home::new();
        let mut spec = spec(&home, &shell.path);
        let mut expected = BTreeMap::new();
        let mut script = String::new();
        for (i, value) in values.iter().enumerate() {
            for name in [format!("VALUE_{i}"), names[i].to_owned()] {
                // Zsh ties some of these names to its own arrays, such as `path` to `PATH`.
                if shell.name != "zsh" || name.starts_with("VALUE") {
                    script += &shell.export(&name, "from the startup file");
                }
                let value = OsString::from_vec(value.to_vec());
                spec.env.set(&name, &value);
                expected.insert(name, value);
            }
        }
        home.startup(&shell, &script);
        let report = run(&home, with_final(spec), shell.name);
        for (name, value) in &expected {
            let got = report.vars.get(name).map(|bytes| OsStr::from_bytes(bytes));
            assert_eq!(got, Some(value.as_os_str()), "{} {name}", shell.name);
        }
    }
}

/// These change how a shell works, so each needs a value that the login shell can use.
#[test]
fn names_that_shells_use_keep_their_values() {
    for shell in login_shells() {
        let home = Home::new();
        let mut spec = spec(&home, &shell.path);
        let special = [
            ("PS4", "> "),
            ("ENV", "/nowhere"),
            ("BASH_ENV", "/nowhere"),
            ("POSIXLY_CORRECT", "mine"),
            ("TMOUT", "0"),
            ("LC_ALL", "C"),
            ("LANG", "ja_JP.SJIS"),
            ("COLUMNS", "120"),
            ("LINES", "40"),
        ];
        let mut script = String::new();
        for (name, value) in special {
            spec.env.set(name, value);
            if name != "POSIXLY_CORRECT" {
                script += &shell.export(name, "C");
            }
        }
        home.startup(&shell, &script);
        let report = run(&home, with_final(spec), shell.name);
        for (name, value) in special {
            assert_eq!(report.var(name), Some(value), "{} {name}", shell.name);
        }
    }
}

/// `CARGO_PKG_NAME` is in the environment of every Cargo test.
#[test]
fn inherited_names_can_be_removed_and_the_rest_stay() {
    const NAME: &str = "CARGO_PKG_NAME";
    let value = std::env::var(NAME).expect("run by Cargo");
    for shell in login_shells() {
        let home = Home::new();
        home.startup(&shell, &shell.export("SEEN", "x"));
        let mut spec = spec(&home, &shell.path);
        spec.env.inherit = true;
        for name in ["ZDOTDIR", "XDG_CONFIG_HOME", "ENV", "BASH_ENV"] {
            spec.env.remove(name);
        }
        let kept = run(&home, with_final(spec.clone()), shell.name);
        assert_eq!(kept.var(NAME), Some(value.as_str()), "{}", shell.name);

        // The startup file doesn't get it either.
        home.startup(
            &shell,
            &match shell.name {
                "fish" => format!("set -q {NAME}; and set -gx SEEN yes; or set -gx SEEN no\n"),
                _ => format!("export SEEN=\"${{{NAME}+yes}}\"\nexport SEEN=\"${{SEEN:-no}}\"\n"),
            },
        );
        let final_env = || FinalEnv::new(FINAL_PATH).without_inherited([NAME]);
        let spawn = RpcSpawn::from(spec.clone()).with_final_env(final_env());
        let removed = run(&home, spawn, shell.name);
        assert_eq!(removed.var(NAME), None, "{}", shell.name);
        assert_eq!(removed.var("SEEN"), Some("no"), "{}", shell.name);
        let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        assert_eq!(removed.var("CARGO_MANIFEST_DIR"), Some(manifest.as_str()));

        // A configured value overrides only this list, not the policy's own removals.
        spec.env.set(NAME, "configured");
        let spawn = RpcSpawn::from(spec.clone()).with_final_env(final_env());
        let configured = run(&home, spawn, shell.name);
        assert_eq!(configured.var(NAME), Some("configured"), "{}", shell.name);
        spec.env.remove(NAME);
        let spawn = RpcSpawn::from(spec).with_final_env(final_env());
        assert_eq!(run(&home, spawn, shell.name).var(NAME), None);
    }
}

/// [`SECRET`] with more text that nothing else has. Other programs can have the same text
/// in their command lines, such as an editor, or these tests in another terminal.
fn unique_secret() -> String {
    let random = RandomState::new().build_hasher().finish();
    format!("{SECRET}-{random:016x}")
}

/// The command line of `pid`, which must not change in the meantime. No process's can show
/// `secret`, which must be [unique](unique_secret).
fn command_line(pid: u32, secret: &str) -> String {
    let deadline = deadline();
    loop {
        let list = processes();
        let lines = list.iter().map(|process| process.line.as_str());
        let shown: Vec<&str> = lines.filter(|line| line.contains(secret)).collect();
        assert!(
            shown.is_empty(),
            "a value is in the process list: {shown:?}"
        );
        let process = list.into_iter().find(|process| process.pid == pid);
        let process = process.expect("the process is listed");
        if process.is_readable() {
            return process.line;
        }
        assert!(
            Instant::now() < deadline,
            "ps can't read its command line: {}",
            process.line
        );
    }
}

/// Checks `pid`'s command line while it runs the final step, and then lets it go on.
/// Returns whether it was seen there before it got to the program. Only the step has the
/// names, without the login shell's line.
///
/// **It's stopped each time before it's checked**, and runs only for a moment in between.
/// So however long `ps` takes, the step can't end without being seen.
fn check_in_step(pid: u32, secret: &str) -> bool {
    let signal = |signal| {
        // SAFETY: a plain signal to this test's own child, which hasn't been reaped.
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, signal) }, 0);
    };
    let deadline = deadline();
    loop {
        signal(libc::SIGSTOP);
        let line = command_line(pid, secret);
        signal(libc::SIGCONT);
        if !line.contains("FINAL_KEY") {
            return false;
        }
        if !line.contains("exec /usr/bin/env") {
            return true;
        }
        assert!(
            Instant::now() < deadline,
            "still in the login shell: {line}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Checks every process three times: in the startup file, in the final step, and in the
/// agent. The login shell has `xtrace` on, inherited or from the startup file, and the
/// error output of every stage must not show a value. `/bin/sh` never gets `xtrace`, so the
/// unit tests check how the script handles it. Each value takes time, so `extra` values
/// make the step longer. Returns whether the step was seen.
fn check_every_stage(shell: &Shell, inherited: bool, extra: usize) -> bool {
    let home = Home::new();
    let (before, go) = (home.path("before"), home.path("go"));
    let mut script = shell.export("FINAL_KEY", "from the startup file");
    script += &shell.pause(&before, &go);
    script += &match (shell.name, inherited) {
        (_, true) => String::new(),
        ("bash", false) => "set -x; export SHELLOPTS\n".to_owned(),
        _ => shell.export("SHELLOPTS", "xtrace"),
    };
    home.startup(shell, &script);
    // All of it: an exit event keeps only the end.
    let stderr = home.path("stderr");
    let vars = [("SHELLOPTS", "xtrace")];
    let vars = if inherited { &vars[..] } else { &[] };
    let login = home.recording_stderr(shell, vars, &stderr);
    let mut spec = spec(&home, &login);
    let secret = unique_secret();
    let value = format!("{secret}-value with spaces");
    spec.env.set("FINAL_KEY", &value);
    for i in 0..extra {
        spec.env.set(format!("EXTRA_{i}"), &secret);
    }
    spec.launch.env = vec![("FINAL_DIR".into(), format!("/{secret}"))];
    let final_path = format!("/{secret}-bin:{SYSTEM_PATH}");
    let spawn = RpcSpawn::from(spec).with_final_env(FinalEnv::new(&final_path));
    let (child, events) = RpcChild::spawn(spawn).expect("spawn");
    let what = format!("{} inherited={inherited}", shell.path);

    wait_for(&before);
    let line = command_line(child.pid(), &secret);
    assert!(line.contains("exec /usr/bin/env "), "{what}: {line}");
    std::fs::write(&go, "").unwrap();
    let in_step = check_in_step(child.pid(), &secret);
    let report = outcome_of(&home, &child, &events).expect("the agent");
    let line = command_line(child.pid(), &secret);
    assert_eq!(line, report.args.join(" "), "{what}");
    assert_eq!(report.var("FINAL_KEY"), Some(value.as_str()), "{what}");
    assert_eq!(report.var("PATH"), Some(final_path.as_str()), "{what}");

    child.close_stdin().unwrap();
    let exit = next_event(&events, "exit");
    assert!(matches!(exit, RpcEvent::Exit { .. }), "{exit:?}");
    let stderr = std::fs::read(&stderr).unwrap();
    let stderr = String::from_utf8_lossy(&stderr);
    assert!(!stderr.contains(&secret), "{what}: {stderr}");
    // It really was on.
    let traced = stderr.lines().any(|line| line.starts_with('+'));
    assert!(traced || shell.name != "bash", "{what}: {stderr}");
    in_step
}

#[test]
fn values_never_reach_the_process_list_or_stderr() {
    for shell in login_shells() {
        for inherited in [true, false] {
            let seen = [300, 600, 900]
                .into_iter()
                .any(|extra| check_every_stage(&shell, inherited, extra));
            assert!(seen, "{}: never seen inside the step", shell.path);
        }
    }
}

/// The variable that tells a test that it's the copy with `SHELLOPTS` in its environment.
const XTRACE_COPY: &str = "AGENT_LINK_TEST_XTRACE_COPY";

/// Here, the startup file uses the configured value, so an `xtrace` in the login shell
/// would show it. A policy can't set `SHELLOPTS`, and a test can't change its own
/// environment safely, so this test runs again in a copy of itself. A lookup must run
/// startup files in the same way as a launch.
#[test]
fn an_inherited_xtrace_never_shows_a_value_that_a_startup_file_uses() {
    if std::env::var_os(XTRACE_COPY).is_none() {
        let name = "final_env::an_inherited_xtrace_never_shows_a_value_that_a_startup_file_uses";
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(XTRACE_COPY, "1")
            .env("SHELLOPTS", "xtrace")
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&output.stdout);
        let passed = output.status.success() && shown.contains("1 passed");
        assert!(passed, "{shown}{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    for shell in login_shells() {
        let home = Home::new();
        let seen = home.path("seen");
        let write_seen = format!("/usr/bin/env > {}\n", shell.word(seen.to_str().unwrap()));
        let auth = match shell.name {
            "fish" => "set -gx AUTH \"Bearer $FINAL_KEY\"\n",
            _ => "export AUTH=\"Bearer $FINAL_KEY\"\n",
        };
        home.startup(&shell, &format!("{write_seen}{auth}"));
        let shellopts_seen = || {
            let text = std::fs::read_to_string(&seen).unwrap();
            std::fs::remove_file(&seen).unwrap();
            text.lines().any(|line| line.starts_with("SHELLOPTS="))
        };
        let mut spec = spec(&home, &shell.path);
        spec.env.inherit = true;
        for name in ["ZDOTDIR", "XDG_CONFIG_HOME", "ENV", "BASH_ENV"] {
            spec.env.remove(name);
        }
        spec.env.set("FINAL_KEY", SECRET);
        let run_and_exit = |spawn: RpcSpawn| {
            let (child, events) = RpcChild::spawn(spawn).expect("spawn");
            let report = outcome_of(&home, &child, &events).expect("the agent");
            child.close_stdin().unwrap();
            match next_event(&events, "exit") {
                RpcEvent::Exit { stderr_tail, .. } => (report, stderr_tail),
                other => panic!("{other:?}"),
            }
        };
        // Without the step, it's passed on as before, and Bash shows the value.
        let (before, stderr) = run_and_exit(spec.clone().into());
        assert!(shellopts_seen(), "{}", shell.path);
        assert!(before.var("SHELLOPTS").is_some(), "{}", shell.path);
        let shown = stderr.contains(SECRET);
        assert_eq!(shown, shell.name == "bash", "{}: {stderr}", shell.path);

        let (after, stderr) = run_and_exit(with_final(spec.clone()));
        assert!(!shellopts_seen(), "{}", shell.path);
        assert_eq!(after.var("SHELLOPTS"), None, "{}", shell.path);
        let auth = format!("Bearer {SECRET}");
        assert_eq!(after.var("AUTH"), Some(auth.as_str()), "{}", shell.path);
        assert!(!stderr.contains(SECRET), "{}: {stderr}", shell.path);

        let mut options = ProgramOptions::default();
        options.shell = Some(shell.path.clone());
        options.cwd = Some(home.dir().to_path_buf());
        options.timeout = super::WAIT;
        find_program(&["ls"], &spec.env, &options).expect("a lookup");
        assert!(!shellopts_seen(), "lookup with {}", shell.path);
    }
}

/// When `history` is on, Bash cuts `HISTFILE` down to 500 lines as it starts, before any
/// script can stop it. An interactive Bash turns `history` on, and an exported `SHELLOPTS`
/// passes that on.
#[test]
fn the_step_never_cuts_down_a_history_file() {
    for shell in installed(&["bash", "zsh"]) {
        for (inherited, exported) in [
            (Some("xtrace"), None),
            (Some("history"), None),
            (None, Some("history")),
        ] {
            let what = format!("{} {inherited:?} {exported:?}", shell.path);
            let home = Home::new();
            let history = home.long_history();
            let mut script = home.keep_history(&shell, &history);
            script += match (exported, shell.name) {
                (None, _) => "",
                (Some(_), "bash") => "export SHELLOPTS\n",
                (Some(_), _) => "export SHELLOPTS=history\n",
            };
            home.startup(&shell, &script);
            let vars: Vec<_> = inherited
                .map(|value| ("SHELLOPTS", value))
                .into_iter()
                .collect();
            let spec = spec(&home, &home.inheriting(&shell, &vars));
            let report = run(&home, with_final(spec), &what);
            assert_eq!(report.var("HISTFILE"), history.to_str(), "{what}");
            let lines = std::fs::read_to_string(&history).unwrap().lines().count();
            assert_eq!(lines, Home::HISTORY_LINES, "{what}");
        }
    }
}

/// In some locales, Bash joins or changes arguments when it expands them. Bash and ksh
/// also read the last byte of some UTF-8 characters and the quote after it as one character.
/// With the arguments in the login shell's line, the text after `あ` or `表` would then run
/// before `exec`.
#[test]
fn arguments_reach_the_agent_unchanged_and_never_run_in_any_locale() {
    let code = "$(: > injected) #";
    let args = [
        "--append-system-prompt",
        "これはテストです",
        "--resume=id",
        "don't stop' --extra-option",
        "",
        "\u{80f}x 中文 한국어 é",
        "あ",
        code,
        "表",
        code,
    ];
    let locales = [
        "ja_JP.SJIS",
        "ja_JP.eucJP",
        "zh_TW.Big5",
        "zh_CN.GBK",
        "ko_KR.eucKR",
        "en_US.UTF-8",
    ];
    let shells = login_shells().into_iter().chain(installed(&["ksh"]));
    for shell in shells {
        let mut same = 0;
        for locale in locales {
            for name in ["LC_ALL", "LC_CTYPE", "LANG"] {
                for configured in [false, true] {
                    // No startup file is known for ksh.
                    if shell.name == "ksh" && !configured {
                        continue;
                    }
                    let what = format!("{} {name}={locale} {configured}", shell.path);
                    let home = Home::new();
                    let marker = home.path("injected");
                    let login = isolated_login(&home, &shell);
                    let mut spec = spec(&home, &login.path);
                    spec.launch = home.agent(&args);
                    if configured {
                        spec.env.set(name, locale);
                    } else {
                        home.startup(&shell, &shell.export(name, locale));
                    }
                    let start = |spawn: RpcSpawn| {
                        let (child, events) = RpcChild::spawn(spawn).expect("spawn");
                        started(&home, &child, &events)
                    };
                    // Without the step, the arguments are in the line. The login shell can
                    // then fail, change them, or run the text.
                    let before = start(spec.clone().into());
                    let _ = std::fs::remove_file(&marker);
                    let after = start(with_final(spec));
                    let after = after.unwrap_or_else(|stderr| panic!("{what}: {stderr}"));
                    assert!(!marker.exists(), "{what}: an argument ran as code");
                    assert_eq!(after.args[2..], args, "{what}");
                    assert_eq!(after.var(name), Some(locale), "{what}");
                    let Some(before) = before.ok().filter(|before| before.args[2..] == args) else {
                        eprintln!("without the step, the login shell misreads its line: {what}");
                        continue;
                    };
                    same += 1;
                    // No other locale variable, and nothing that held its value.
                    let mut changed = changed(&before, &after);
                    changed.remove("PATH");
                    assert_eq!(changed, BTreeSet::new(), "{what}");
                }
            }
        }
        assert!(same > 0, "{}", shell.path);
    }
}

/// `/bin/sh` drops functions it can't import. Bash 3.2 can't read `;;&`, and dash
/// discards the exported function entries entirely.
#[test]
fn a_function_that_sh_cannot_read_changes_nothing_else() {
    for shell in installed(&["bash"]) {
        let home = Home::new();
        home.startup(
            &shell,
            "simple() { :; }\nexport -f simple\n\
             eval 'newer() { case $1 in a) : ;;& b) : ;; esac; }' 2> /dev/null \
             && export -f newer\n",
        );
        let mut spec = spec(&home, &shell.path);
        spec.env.set("FINAL_KEY", SECRET);
        let before = run(&home, spec.clone(), &shell.path);
        let after = run(&home, with_final(spec), &shell.path);
        assert!(before.vars.contains_key("BASH_FUNC_simple%%"));
        let names = ["BASH_FUNC_simple%%", "BASH_FUNC_newer%%"];
        let mut sh = Command::new("/bin/sh");
        sh.env_clear().args(["-c", "exec /usr/bin/env -0"]);
        for name in names {
            if let Some(value) = before.vars.get(name) {
                sh.env(name, OsStr::from_bytes(value));
            }
        }
        let passed = sh.output().expect("run /bin/sh");
        assert!(passed.status.success());
        let mut changed = changed(&before, &after);
        changed.remove("PATH");
        for name in names {
            let prefix = format!("{name}=");
            let expected = passed
                .stdout
                .split(|&byte| byte == 0)
                .find_map(|entry| entry.strip_prefix(prefix.as_bytes()));
            assert_eq!(
                after.vars.get(name).map(Vec::as_slice),
                expected,
                "{} {name}",
                shell.path
            );
            changed.remove(name);
        }
        assert_eq!(changed, BTreeSet::new(), "{}", shell.path);
    }
}

/// Variables that Bash reads as exported functions.
fn functions<'a>(names: &[&'a str], body: &str) -> Vec<(String, String)> {
    let var = |name: &&'a str| (format!("BASH_FUNC_{name}%%"), format!("() {{ {body}; }}"));
    names.iter().map(var).collect()
}

/// No body may call a replaced name: that would recurse.
#[test]
fn exported_functions_never_change_the_result() {
    let bodies = [
        "return 0",
        "return 1",
        "builtin echo fake",
        "builtin export FINAL_KEY=fake PATH=/fake; builtin unset KEPT_KEY",
    ];
    let sets: [&[&str]; 2] = [
        &["[", "test", "printf"],
        &[
            "[",
            "test",
            "printf",
            "command",
            "read",
            "echo",
            ":",
            "break",
            "eval",
            "exit",
            "export",
            "set",
            "shift",
            "unset",
            "case",
            "while",
            "do",
            "FINAL_KEY",
            "REMOVED_KEY",
        ],
    ];
    for shell in login_shells() {
        for names in sets {
            for body in bodies {
                let what = format!("{} {names:?} {body}", shell.path);
                let home = Home::new();
                let mut startup = shell.export("i", "kept");
                let functions = functions(names, body);
                let mut vars = vec![("REMOVED_KEY", "inherited")];
                if shell.name == "bash" {
                    // The fixture wrapper's /bin/sh may drop function entries on import.
                    // Define them inside Bash, before it execs the final /bin/sh.
                    for name in names {
                        startup +=
                            &format!("function {name} {{ {body}; }}\nbuiltin export -f {name}\n");
                    }
                } else {
                    vars.extend(functions.iter().map(|(n, v)| (n.as_str(), v.as_str())));
                }
                home.startup(&shell, &startup);
                let login = isolated_login(&home, &shell);
                let mut spec = spec(&home, &home.inheriting(&login, &vars));
                spec.env
                    .set("FINAL_KEY", "final")
                    .set("KEPT_KEY", "kept")
                    .remove("REMOVED_KEY");
                if shell.name == "bash" {
                    let before = run(&home, spec.clone(), &what);
                    for (name, _) in &functions {
                        assert!(
                            before.vars.contains_key(name),
                            "{what}: {name} wasn't exported"
                        );
                    }
                }
                let report = run(&home, with_final(spec), &what);
                assert_eq!(report.var("FINAL_KEY"), Some("final"), "{what}");
                assert_eq!(report.var("KEPT_KEY"), Some("kept"), "{what}");
                assert_eq!(report.var("REMOVED_KEY"), None, "{what}");
                assert_eq!(report.var("PATH"), Some(FINAL_PATH), "{what}");
            }
        }
    }
}

/// The login shell runs only one command, `exec`. Replacing it can stop the launch, but
/// never start the agent with other values.
#[test]
fn a_replaced_exec_starts_the_right_agent_or_none() {
    for shell in installed(&["bash"]) {
        for (body, starts) in [
            ("return 0", false),
            ("return 1", false),
            ("builtin exec \"$@\"", true),
            ("builtin exec /usr/bin/env -i \"$@\"", false),
            (
                "builtin export FINAL_KEY=fake PATH=/fake; builtin exec \"$@\"",
                true,
            ),
        ] {
            let what = format!("{} {body}", shell.path);
            let home = Home::new();
            let functions = functions(&["exec"], body);
            let vars = [(functions[0].0.as_str(), functions[0].1.as_str())];
            let mut spec = spec(&home, &home.inheriting(&shell, &vars));
            spec.env.set("FINAL_KEY", SECRET).remove("REMOVED_KEY");
            match outcome(&home, with_final(spec)) {
                Ok(report) => {
                    assert!(starts, "{what}");
                    assert_eq!(report.var("FINAL_KEY"), Some(SECRET), "{what}");
                    assert_eq!(report.var("PATH"), Some(FINAL_PATH), "{what}");
                }
                Err(stderr) => {
                    assert!(!starts, "{what}: {stderr}");
                    assert!(!stderr.contains(SECRET), "{what}: {stderr}");
                }
            }
        }
    }
}

/// Zsh starts a program under the name in `ARGV0`. Under another name, Bash as `/bin/sh`
/// would run `BASH_ENV`, and wouldn't be in POSIX mode, so functions could replace `exec`.
/// `env` starts it under its own name.
#[test]
fn another_program_name_does_not_let_functions_replace_commands() {
    for shell in installed(&["zsh"]) {
        let home = Home::new();
        let bash_env = home.path("bash-env");
        let mut script = format!(
            "echo > {}\n",
            shell.word(home.path("bash-env-ran").to_str().unwrap())
        );
        for name in [
            ":", "break", "eval", "exec", "exit", "export", "set", "shift", "unset",
        ] {
            script += &format!("function {name} {{ builtin echo fake; }}\n");
        }
        std::fs::write(&bash_env, script).unwrap();
        home.startup(
            &shell,
            &(shell.export("ARGV0", "other")
                + &shell.export("BASH_ENV", bash_env.to_str().unwrap())
                + &shell.export("REMOVED_KEY", "from the startup file")
                + &shell.export("FINAL_KEY", "from the startup file")),
        );
        let mut spec = spec(&home, &shell.path);
        spec.env.set("FINAL_KEY", "final").remove("REMOVED_KEY");
        let report = run(&home, with_final(spec), &shell.path);
        assert_eq!(report.var("FINAL_KEY"), Some("final"));
        assert_eq!(report.var("REMOVED_KEY"), None);
        assert_eq!(report.var("PATH"), Some(FINAL_PATH));
        assert!(!home.path("bash-env-ran").exists());
    }
}

/// Zsh expands global aliases anywhere in a command.
#[test]
fn global_aliases_never_change_a_word() {
    for shell in installed(&["zsh"]) {
        let home = Home::new();
        home.startup(
            &shell,
            "alias -g -- FINAL_KEY=fake REMOVED_KEY=fake PATH=fake agent-link=fake --=fake \
             --flag=fake --process-peer=fake\n",
        );
        let mut spec = spec(&home, &shell.path);
        spec.env.set("FINAL_KEY", "final").remove("REMOVED_KEY");
        let report = run(&home, with_final(spec), &shell.path);
        assert_eq!(report.var("FINAL_KEY"), Some("final"));
    }
}

/// Without its temporary variables, the step can't know the final values.
#[test]
fn the_agent_never_starts_if_a_value_is_lost() {
    for shell in installed(&["bash", "zsh"]) {
        let home = Home::new();
        let found = home.path("found");
        home.startup(
            &shell,
            &format!(
                "names=$(/usr/bin/env | /usr/bin/sed -n 's/^\\(AGENT_LINK_[A-Za-z0-9_]*\\)=.*/\\1/p' \
                 | /usr/bin/tail -n 1)\necho \"$names\" > {}\nunset \"$names\"\n",
                shell.word(found.to_str().unwrap())
            ),
        );
        let mut spec = spec(&home, &shell.path);
        spec.env.set("FINAL_KEY", SECRET);
        let stderr = outcome(&home, with_final(spec)).expect_err("the agent started");
        let found = std::fs::read_to_string(found).unwrap();
        assert!(
            found.starts_with("AGENT_LINK_"),
            "nothing was unset: {found}"
        );
        assert!(stderr.contains("agent-link"), "{}: {stderr}", shell.path);
        assert!(!stderr.contains(SECRET), "{}: {stderr}", shell.path);
    }
}

/// Passing it on could cut down a history file, show values, or add POSIX mode and
/// `POSIXLY_CORRECT` to every Bash that the agent starts.
#[test]
fn an_exported_shellopts_is_never_passed_on_and_nothing_else_changes() {
    for shell in login_shells() {
        for shell_options in [
            "xtrace",
            "allexport",
            "allexport:xtrace",
            "errexit:nounset:pipefail",
            "noglob:noclobber",
        ] {
            let what = format!("{} {shell_options}", shell.path);
            let home = Home::new();
            let mut startup = shell.export("i", "kept");
            let login = if shell.name == "bash" {
                // Enable these after system startup, which can run arbitrary shell code.
                // With allexport, that could export a host's entire set of functions.
                for option in shell_options.split(':') {
                    startup += &format!("set -o {option}\n");
                }
                startup += "export SHELLOPTS\n";
                isolated_login(&home, &shell).path
            } else {
                home.inheriting(&shell, &[("SHELLOPTS", shell_options)])
            };
            home.startup(&shell, &startup);
            let mut spec = spec(&home, &login);
            spec.env.set("FINAL_KEY", "final").remove("REMOVED_KEY");
            let before = run(&home, spec.clone(), &what);
            let after = run(&home, with_final(spec), &what);
            assert!(before.var("SHELLOPTS").is_some(), "{what}");
            assert_eq!(after.var("SHELLOPTS"), None, "{what}");
            assert_eq!(after.var("POSIXLY_CORRECT"), None, "{what}");
            let mut changed = changed(&before, &after);
            changed.remove("PATH");
            changed.remove("SHELLOPTS");
            assert_eq!(changed, BTreeSet::new(), "{what}");
        }
    }
}

/// A launch can remove `SHELLOPTS`, so it can use the same policy as its lookup. The agent
/// never gets one, whether the login shell inherits it or a startup file exports it. Without
/// the step, the agent gets it in both cases.
#[test]
fn a_launch_can_remove_shellopts_and_the_agent_never_gets_one() {
    for shell in login_shells() {
        for inherited in [true, false] {
            let what = format!("{} inherited={inherited}", shell.path);
            let home = Home::new();
            let export = match shell.name {
                "bash" => "export SHELLOPTS\n".to_owned(),
                _ => shell.export("SHELLOPTS", "xtrace"),
            };
            home.startup(&shell, if inherited { "" } else { &export });
            let vars = [("SHELLOPTS", "xtrace")];
            let vars = if inherited { &vars[..] } else { &[] };
            let login = home.inheriting(&shell, vars);
            let mut removing = spec(&home, &login);
            removing.env.remove("SHELLOPTS");
            let before = run(&home, removing.clone(), &what);
            assert!(before.var("SHELLOPTS").is_some(), "{what}");
            let listed = FinalEnv::new(FINAL_PATH).without_inherited(["SHELLOPTS"]);
            for spawn in [
                with_final(removing.clone()),
                RpcSpawn::from(spec(&home, &login)).with_final_env(listed),
            ] {
                let report = run(&home, spawn, &what);
                assert_eq!(report.var("SHELLOPTS"), None, "{what}");
            }
        }
    }
}

/// If Bash left POSIX mode too early, the function would replace `exec`.
#[test]
fn posix_mode_can_be_configured_or_removed() {
    for shell in login_shells() {
        for shell_options in ["", "allexport"] {
            let what = format!("{} {shell_options}", shell.path);
            let home = Home::new();
            home.startup(&shell, &shell.export("i", "kept"));
            let functions = functions(&["eval", "export", "shift", "unset"], "builtin echo fake");
            let mut vars: Vec<(&str, &str)> = functions
                .iter()
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .collect();
            if !shell_options.is_empty() {
                vars.push(("SHELLOPTS", shell_options));
            }
            let mut spec = spec(&home, &home.inheriting(&shell, &vars));
            spec.env.set("FINAL_KEY", "final");
            let mut removing = spec.clone();
            // It comes first, and more removals and values follow it.
            removing.env.remove("POSIXLY_CORRECT").remove("REMOVED_KEY");
            let report = run(&home, with_final(removing), &what);
            assert_eq!(report.var("POSIXLY_CORRECT"), None, "{what}");
            assert_eq!(report.var("FINAL_KEY"), Some("final"), "{what}");

            for value in ["", "mine"] {
                let mut setting = spec.clone();
                setting.env.set("POSIXLY_CORRECT", value);
                let report = run(&home, with_final(setting), &what);
                assert_eq!(report.var("POSIXLY_CORRECT"), Some(value), "{what}");
                assert_eq!(report.var("FINAL_KEY"), Some("final"), "{what}");
            }
        }
    }
}

/// Refused by both `preflight` and `spawn`, before the login shell starts.
fn refusal(home: &Home, env: EnvPolicy, final_env: impl Fn() -> FinalEnv) -> EnvNameError {
    let started = home.path("started");
    let stub = home.path("stub-shell");
    write_exec(&stub, &format!("echo > '{}'", started.display()));
    let spawn = || {
        let mut spec = spec(home, stub.to_str().unwrap());
        spec.env = env.clone();
        RpcSpawn::from(spec).with_final_env(final_env())
    };
    let Err(Error::EnvName(error)) = spawn().preflight() else {
        panic!("preflight accepted {env:?}");
    };
    match RpcChild::spawn(spawn()) {
        Err(Error::EnvName(again)) => assert_eq!(again, error),
        Err(other) => panic!("{env:?}: {other}"),
        Ok(_) => panic!("started with {env:?}"),
    }
    assert!(!started.exists(), "{env:?}: the shell started");
    error
}

/// Names that at least one shell can't keep, measured with the shells installed here, and
/// two that do something else when they change.
const CANNOT_SET: [&str; 45] = [
    "_",
    "A__z",
    "ARGV0",
    "BASHOPTS",
    "BASHPID",
    "BASH_ALIASES",
    "BASH_ARGC",
    "BASH_ARGV",
    "BASH_CMDS",
    "BASH_COMMAND",
    "BASH_LINENO",
    "BASH_MONOSECONDS",
    "BASH_SOURCE",
    "BASH_SUBSHELL",
    "BASH_VERSINFO",
    "BASH_XTRACEFD",
    "DIRSTACK",
    "EGID",
    "EPOCHREALTIME",
    "EPOCHSECONDS",
    "ERRNO",
    "EUID",
    "FUNCNAME",
    "GID",
    "GROUPS",
    "HISTCMD",
    "HISTFILESIZE",
    "IFS",
    "KSH_VERSION",
    "LINENO",
    "OPTIND",
    "PIPESTATUS",
    "PPID",
    "RANDOM",
    "REPORTMEMORY",
    "REPORTTIME",
    "SECONDS",
    "SHELLOPTS",
    "SHLVL",
    "SRANDOM",
    "TTYIDLE",
    "UID",
    "USERNAME",
    "ZSH_EVAL_CONTEXT",
    "ZSH_SUBSHELL",
];
/// Bash can't remove `SHELLOPTS` either, but `/bin/sh` never gets one, so a launch can.
const CANNOT_REMOVE: [&str; 11] = [
    "_",
    "BASHOPTS",
    "BASH_VERSINFO",
    "BASH_XTRACEFD",
    "EUID",
    "HISTCMD",
    "LINENO",
    "OPTIND",
    "PPID",
    "SHLVL",
    "UID",
];

#[test]
fn names_the_shell_cannot_keep_are_refused_before_anything_starts() {
    let home = Home::new();
    let plain = || FinalEnv::new(FINAL_PATH);
    for name in CANNOT_SET.into_iter().chain(["signals"]) {
        let expected = EnvNameError::CannotSet { name: name.into() };
        assert_eq!(check_name(name), Err(expected.clone()), "{name}");
        let mut env = home.env();
        env.set(name, SECRET);
        let error = refusal(&home, env, plain);
        assert_eq!(error, expected, "{name}");
        let shown = format!("{error} {error:?}");
        assert!(shown.contains(name) && !shown.contains(SECRET), "{shown}");
    }
    for name in CANNOT_REMOVE {
        let expected = EnvNameError::CannotRemove { name: name.into() };
        let mut env = home.env();
        env.remove(name);
        let error = refusal(&home, env, plain);
        assert_eq!(error, expected, "{name}");
        assert!(error.to_string().contains(name), "{error}");
        let error = refusal(&home, home.env(), || plain().without_inherited([name]));
        assert_eq!(error, expected, "{name}");
    }

    // Names can come from anywhere in the launch.
    let edits: [fn(&mut RpcSpawnSpec); 2] = [
        |spec| spec.launch.env = vec![("UID".into(), SECRET.into())],
        |spec| spec.launch.env_defaults = vec![("UID".into(), SECRET.into())],
    ];
    for edit in edits {
        let mut spec = spec(&home, "/bin/sh");
        edit(&mut spec);
        preflight(&spec).expect("launches without the step haven't changed");
        let error = with_final(spec).preflight().unwrap_err();
        let expected = EnvNameError::CannotSet { name: "UID".into() };
        assert!(
            matches!(&error, Error::EnvName(e) if *e == expected),
            "{error}"
        );
    }

    // A name that is set and then removed is only removed, and these can be.
    for name in [
        "RANDOM",
        "SECONDS",
        "HISTFILESIZE",
        "POSIXLY_CORRECT",
        "USERNAME",
        "SHELLOPTS",
    ] {
        let mut spec = spec(&home, "/bin/sh");
        spec.env.set(name, "x").remove(name).remove(name);
        with_final(spec).preflight().expect(name);
    }
    let listed = FinalEnv::new(FINAL_PATH).without_inherited(["SHELLOPTS"]);
    let spawn = RpcSpawn::from(spec(&home, "/bin/sh")).with_final_env(listed);
    spawn.preflight().expect("SHELLOPTS");
    for name in [
        "PATH",
        "HOME",
        "i",
        "_x",
        "COLUMNS",
        "LC_ALL",
        "POSIXLY_CORRECT",
        "uid",
    ] {
        check_name(name).expect(name);
    }
}

#[test]
fn invalid_and_duplicate_names_are_refused_before_anything_starts() {
    let home = Home::new();
    let plain = || FinalEnv::new(FINAL_PATH);
    let not_utf8 = OsString::from_vec(b"A\xff".to_vec());
    for name in [
        "", "1A", "A-B", "A B", "A.B", "A\nB", "é", "A;B", "$(x)", "a[0]", "A\0",
    ] {
        assert!(
            matches!(check_name(name), Err(EnvNameError::Invalid { .. })),
            "{name:?}"
        );
        let mut env = home.env();
        env.set(name, SECRET);
        let error = refusal(&home, env, plain);
        assert!(matches!(error, EnvNameError::Invalid { .. }), "{name:?}");
        assert!(!format!("{error} {error:?}").contains(SECRET), "{error}");
        let mut env = home.env();
        env.remove(name);
        let error = refusal(&home, env, plain);
        assert!(matches!(error, EnvNameError::Invalid { .. }), "{name:?}");
        let error = refusal(&home, home.env(), || plain().without_inherited([name]));
        assert!(matches!(error, EnvNameError::Invalid { .. }), "{name:?}");
    }
    let mut env = home.env();
    env.set(not_utf8, SECRET);
    let error = refusal(&home, env, plain);
    assert!(matches!(error, EnvNameError::Invalid { .. }), "{error}");

    // A whole assignment in place of a name: its value isn't repeated.
    let assignment = format!("API_KEY={SECRET}");
    let expected = EnvNameError::Invalid {
        name: "API_KEY".into(),
    };
    assert_eq!(check_name(&assignment), Err(expected.clone()));
    let error = refusal(&home, home.env(), || {
        plain().without_inherited([assignment.as_str()])
    });
    assert_eq!(error, expected);

    for names in [["KEY", "KEY"], ["KEY", "PATH"]] {
        let expected = EnvNameError::Duplicate {
            name: names[1].into(),
        };
        let error = refusal(&home, home.env(), || plain().without_inherited(names));
        assert_eq!(error, expected);
    }
    let error = refusal(&home, home.env(), || {
        plain()
            .without_inherited(["KEY"])
            .without_inherited(["KEY"])
    });
    let expected = EnvNameError::Duplicate { name: "KEY".into() };
    assert_eq!(error, expected);
    // The policy's own lists work as before: the last value wins.
    let mut spec = spec(&home, "/bin/sh");
    spec.env.set("KEY", "1").set("KEY", "2");
    spec.env.remove("OTHER").remove("OTHER");
    with_final(spec).preflight().unwrap();
}

/// A name would be searched for again, perhaps in the working folder, and Zsh could run a
/// builtin instead.
#[test]
fn the_step_needs_the_programs_absolute_path() {
    let home = Home::new();
    for launcher in ["agent", "./agent", "bin/agent", "-l", "", "~/agent"] {
        let mut spec = spec(&home, "/bin/sh");
        spec.launch.launcher = launcher.into();
        let error = with_final(spec.clone()).preflight().expect_err(launcher);
        assert!(
            matches!(error, Error::InvalidInput(_)),
            "{launcher}: {error}"
        );
        let error = RpcChild::spawn(with_final(spec)).expect_err(launcher);
        assert!(
            matches!(error, Error::InvalidInput(_)),
            "{launcher}: {error}"
        );
    }
    let mut spec = spec(&home, "/bin/sh");
    spec.launch.args.push("a\nb".into());
    let error = with_final(spec).preflight().unwrap_err();
    assert!(matches!(error, Error::InvalidInput(_)), "{error}");
}

/// The process group still includes what the startup file left running.
#[test]
fn cleanup_still_covers_the_whole_process_group() {
    for shell in installed(&["bash", "zsh"]) {
        let home = Home::new();
        let pid_file = home.path("pid");
        home.startup(
            &shell,
            &format!(
                "/bin/sleep 300 &\necho $! > {}\n",
                shell.word(pid_file.to_str().unwrap())
            ),
        );
        let (child, events) = RpcChild::spawn(with_final(spec(&home, &shell.path))).unwrap();
        let report = outcome_of(&home, &child, &events).unwrap();
        let left = std::fs::read_to_string(&pid_file).unwrap();
        let left: libc::pid_t = left.trim().parse().unwrap();
        let alive = |pid: libc::pid_t| {
            // SAFETY: signal 0 only checks that the process exists.
            unsafe { libc::kill(pid, 0) == 0 }
        };
        assert!(alive(left) && alive(report.pid as libc::pid_t));
        drop(child);
        let deadline = deadline();
        while alive(left) || alive(report.pid as libc::pid_t) {
            assert!(Instant::now() < deadline, "{}", shell.path);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// A missing program fails in the same way as it does without the step.
#[test]
fn a_missing_program_exits_with_its_path_in_stderr() {
    for shell in login_shells() {
        let home = Home::new();
        let mut spec = spec(&home, &shell.path);
        let missing = home.path("missing agent");
        spec.launch.launcher = missing.to_str().unwrap().into();
        spec.env.set("FINAL_KEY", SECRET);
        let stderr = outcome(&home, with_final(spec)).expect_err("a missing program");
        assert!(stderr.contains("missing agent"), "{}: {stderr}", shell.path);
        assert!(!stderr.contains(SECRET), "{}: {stderr}", shell.path);
    }
}

#[test]
fn logs_and_debug_output_never_show_values_or_arguments() {
    logger::install();
    let home = Home::new();
    let mut spec = spec(&home, "/bin/sh");
    spec.log_key = "final-env-log".into();
    spec.env.set("FINAL_KEY", SECRET);
    let final_env = FinalEnv::new(format!("/{SECRET}")).without_inherited(["OTHER_KEY"]);
    let shown = format!("{final_env:?} {final_env:#?}");
    assert!(
        shown.contains("OTHER_KEY") && !shown.contains(SECRET),
        "{shown}"
    );

    let spawn = RpcSpawn::from(spec).with_final_env(final_env);
    let shown = format!("{spawn:?} {spawn:#?}");
    assert!(shown.contains("OTHER_KEY"), "{shown}");
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(
        !shown.contains("two words"),
        "arguments can be private: {shown}"
    );
    run(&home, spawn, "/bin/sh");
    let lines = logger::lines();
    assert!(lines.iter().any(|line| line.contains("final-env-log")));
    let shown: Vec<_> = lines.iter().filter(|line| line.contains(SECRET)).collect();
    assert_eq!(shown, [&""; 0]);
}

/// On macOS, the protected `/bin/sh` never gets `DYLD_` variables, so the step can only
/// restore configured ones.
#[cfg(target_os = "macos")]
#[test]
fn configured_dyld_values_reach_the_agent() {
    let home = Home::new();
    for shell in login_shells() {
        let mut spec = spec(&home, &shell.path);
        spec.env
            .set("DYLD_FALLBACK_LIBRARY_PATH", "/nowhere:/usr/lib");
        let report = run(&home, with_final(spec), shell.name);
        let value = report.var("DYLD_FALLBACK_LIBRARY_PATH");
        assert_eq!(value, Some("/nowhere:/usr/lib"), "{}", shell.name);
    }
}

/// Old and new inputs both work, without type annotations.
#[test]
fn spawn_accepts_both_inputs() {
    let home = Home::new();
    let shell = Shell {
        name: "sh",
        path: "/bin/sh".into(),
    };
    let old = run(&home, spec(&home, &shell.path), "old");
    assert_eq!(old.var("PATH"), Some(SYSTEM_PATH));
    let plain = RpcSpawn::from(spec(&home, &shell.path));
    assert!(plain.final_env.is_none());
    plain.preflight().unwrap();
    let plain = run(&home, plain, "without the step");
    assert_eq!(changed(&old, &plain), BTreeSet::new());
    let mut new: RpcSpawn = spec(&home, &shell.path).into();
    new.spec.env.set("ADDED", "later");
    new.final_env = Some(FinalEnv::new(FINAL_PATH));
    let new = run(&home, new, "new");
    assert_eq!(new.var("PATH"), Some(FINAL_PATH));
    assert_eq!(new.var("ADDED"), Some("later"));
    assert!(Path::new(&new.args[0]).is_absolute());
}
