//! Tests that run this program again, so that whole checks run against scripted stubs
//! (`stubs`). None starts an agent CLI. A failure never prints what a check printed.

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::offline::assert_private_values_hidden;
use super::output::Label;
use super::processes::lock;
use super::run::{ONE_AT_A_TIME, parse_version, private_folder};
use super::stubs::{
    LATE_MARKER, SCRIPTED_CLAUDE, SCRIPTED_CODEX, SCRIPTED_LIST, SCRIPTED_OPENCODE,
};

/// Runs this test program again with stubs only: nothing is inherited, the home folder is
/// empty and `/bin/sh` is the login shell. `program` is always set, so the search for an
/// installed CLI never runs. No check run this way may save a sample, even when asked to.
/// Returns whether the run passed, and everything it printed.
fn rerun(args: &[&str], program: &Path, opt_in: Option<&str>) -> (bool, String) {
    let home = private_folder().unwrap();
    let sample = program.with_file_name("sample");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(args)
        .env_clear()
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("SHELL", "/bin/sh")
        .env("AGENT_LINK_EVIDENCE_PROGRAM", program)
        .env("AGENT_LINK_EVIDENCE_SAMPLE", &sample)
        .current_dir(home.path())
        .stdin(Stdio::null());
    if let Some(name) = opt_in {
        command.env("AGENT_LINK_EVIDENCE_CHECK", name);
    }
    let output = agent_link::proc::output_with_timeout(command, Duration::from_secs(90))
        .unwrap()
        .unwrap();
    assert!(!sample.exists(), "a check saved a sample");
    let text = [output.stdout, output.stderr].concat();
    (output.status.success(), String::from_utf8(text).unwrap())
}

fn stub(path: PathBuf, script: &str) -> PathBuf {
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o700)).unwrap();
    path
}

/// The stubs create `started` whenever they run, even for `--version`. They print no
/// version, so a check that starts one stops there.
pub(super) fn live_checks_start_only_when_named_and_with_their_own_program() {
    let _only = lock(&ONE_AT_A_TIME);
    let folder = private_folder().unwrap();
    let path = |name: &str| folder.path().join(name);
    let started = path("started");
    let script = format!("#!/bin/sh\n: > '{}'\n", started.display());
    let (codex, claude) = (stub(path("codex"), &script), stub(path("claude"), &script));
    let check = "codex_model_lookup";
    let one = ["--ignored", "--exact", check, "--test-threads=1"];
    let stops = |program: &Path, opt_in: Option<&str>, expected: &str, starts: bool| {
        let (passed, text) = rerun(&one, program, opt_in);
        assert_eq!(started.exists(), starts, "whether a program started");
        let _ = std::fs::remove_file(&started);
        assert!(!passed);
        assert!(text.contains(&format!("evidence stopped: {expected}\n")));
    };
    for opt_in in [None, Some(""), Some("codex"), Some("claude_model_lookup")] {
        stops(&codex, opt_in, "not-opted-in", false);
    }
    // A launcher may be a symlink to a versioned file, but not to another agent's CLI.
    std::fs::create_dir_all(path("versions")).unwrap();
    std::fs::create_dir_all(path("bin")).unwrap();
    std::fs::create_dir_all(path("wrong")).unwrap();
    let versioned = stub(path("versions/0.172.0"), &script);
    let link = path("bin/codex");
    std::os::unix::fs::symlink(&versioned, &link).unwrap();
    let wrong = path("wrong/codex");
    std::os::unix::fs::symlink(&claude, &wrong).unwrap();
    for program in [&claude, &versioned, &wrong] {
        stops(program, Some(check), "program-unexpected", false);
    }
    // Controls: with the right name and program, the stub does start.
    for program in [&codex, &link] {
        stops(program, Some(check), "version-unknown", true);
    }
}

/// The names of the ignored tests, as this test program lists them.
fn ignored_checks(program: &Path) -> Vec<String> {
    let (passed, text) = rerun(&["--ignored", "--list", "--format=terse"], program, None);
    assert!(passed);
    let names = text.lines().filter_map(|line| line.strip_suffix(": test"));
    names.map(Into::into).collect()
}

pub(super) fn ignored_checks_all_need_their_own_name() {
    let _only = lock(&ONE_AT_A_TIME);
    let folder = private_folder().unwrap();
    let started = folder.path().join("started");
    let script = format!("#!/bin/sh\n: > '{}'\n", started.display());
    // No agent's launcher has this name, so no check can go further than its name.
    let program = stub(folder.path().join("no-agent"), &script);
    let names = ignored_checks(&program);
    assert!(names.len() > 15, "the ignored tests weren't listed");

    // `--ignored` alone starts nothing.
    let (passed, text) = rerun(&["--ignored", "--test-threads=1"], &program, None);
    assert!(!passed && text.contains(&format!("0 passed; {} failed;", names.len())));
    let refused = text.matches("evidence stopped: not-opted-in\n").count();
    assert_eq!(refused, names.len(), "an ignored check ran without opt-in");

    // Each check's own name lets it continue, but only as far as its program. These two
    // need no program, so their own names would run them.
    let no_agent = [
        "login_shell_adds_no_agent_session_variables",
        "sandbox_blocks_programs_and_remote_connections",
    ];
    for name in names
        .iter()
        .filter(|name| !no_agent.contains(&name.as_str()))
    {
        let args = ["--ignored", "--exact", name.as_str(), "--test-threads=1"];
        let (passed, text) = rerun(&args, &program, Some(name));
        assert!(!passed && text.contains("evidence stopped: program-unexpected\n"));
    }
    assert!(!started.exists(), "a program started");
}

/// Runs one live check against the stub at `program`. Returns whether it passed, and its
/// rows as `name: label`. Each row must be fixed text: a label, the platform or a version.
fn check_stub(check: &str, program: &Path) -> (bool, Vec<String>) {
    let args = [
        "--ignored",
        "--exact",
        check,
        "--test-threads=1",
        "--nocapture",
    ];
    let (passed, text) = rerun(&args, program, Some(check));
    assert_private_values_hidden(&text);
    let rows = text.lines().filter_map(|l| l.split_once("evidence "));
    let rows: Vec<String> = rows.map(|(_, row)| row.to_owned()).collect();
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    for row in &rows {
        let (_, value) = row.split_once(": ").unwrap();
        let label = Label::ALL.iter().any(|label| label.text() == value);
        assert!(
            label || value == platform || parse_version(value).is_some(),
            "not a label"
        );
    }
    assert!(has(&rows, "processes-left: no"));
    (passed, rows)
}

fn has(rows: &[String], row: &str) -> bool {
    rows.iter().any(|found| found == row)
}

fn log_lines(program: &Path, prefix: &str) -> Vec<String> {
    let log = std::fs::read_to_string(program.with_file_name("log")).unwrap_or_default();
    let lines = log.lines().filter_map(|line| line.strip_prefix(prefix));
    lines.map(Into::into).collect()
}

pub(super) fn codex_lookup_waits_for_its_marker_and_prints_only_labels() {
    let _only = lock(&ONE_AT_A_TIME);
    let folder = private_folder().unwrap();
    let codex = stub(folder.path().join("codex"), LATE_MARKER);
    let check = "codex_model_lookup";
    let args = [
        "--ignored",
        "--exact",
        check,
        "--test-threads=1",
        "--nocapture",
    ];
    let (passed, text) = rerun(&args, &codex, Some(check));
    assert!(passed, "the scripted lookup failed");
    assert!(text.contains("evidence processes-left: no\n"));
    assert_private_values_hidden(&text);
    assert!(text.contains("evidence mcp-during-lookup: started\n"));
    assert!(text.contains("evidence known-format: yes\n"));
    // Nothing about the list is printed: not its size, its pages or their shape.
    let rows = text.lines().filter_map(|l| l.split_once("evidence "));
    for (_, row) in rows {
        let name = row.split_once(':').unwrap().0;
        assert!(
            [
                "platform",
                "version",
                "processes-killed-after-close",
                "mcp-during-lookup",
                "known-format",
                "version-after",
                "processes-left",
                "outcome",
            ]
            .contains(&name),
            "an unexpected row was printed"
        );
    }
}

pub(super) fn the_codex_thread_check_uses_a_new_folder_for_each_process() {
    let _only = lock(&ONE_AT_A_TIME);
    let folder = private_folder().unwrap();
    let codex = stub(folder.path().join("codex"), SCRIPTED_CODEX);
    let check = "codex_thread_model_and_effort";
    let args = [
        "--ignored",
        "--exact",
        check,
        "--test-threads=1",
        "--nocapture",
    ];
    let (passed, text) = rerun(&args, &codex, Some(check));
    assert!(passed, "the scripted thread check failed");
    assert!(text.contains("evidence processes-left: no\n"));
    assert_private_values_hidden(&text);
    for row in [
        "thread-choices: different",
        "new-thread-1-model: matched",
        "new-thread-1-effort: matched",
        "mcp-with-thread: started",
        "new-thread-2-model: matched",
        "new-thread-2-effort: matched",
        "resumed-thread-model: kept-saved",
        "resumed-thread-effort: kept-saved",
        "resumed-thread-id: matched",
        "resume-without-turn: needs-turn-first",
        "resume-after-turn: passed",
    ] {
        assert!(text.contains(&format!("evidence {row}\n")));
    }
    let log = std::fs::read_to_string(folder.path().join("log")).unwrap();
    assert_eq!(log.lines().filter(|line| *line == "prompt").count(), 1);
    let processes = log.lines().filter_map(|line| line.strip_prefix("process "));
    let processes: Vec<_> = processes.filter_map(|p| p.rsplit_once(' ')).collect();
    // The model list, the baseline, two new threads and two resumes.
    assert_eq!(processes.len(), 6);
    let folders: HashSet<_> = processes.iter().map(|(folder, _)| *folder).collect();
    assert_eq!(folders.len(), 6, "two processes shared a folder");
    assert!(processes.iter().all(|(_, files)| *files == "0"));
}

/// `rerun` also fails if a lookup saves a sample.
pub(super) fn model_lookups_print_one_answer_about_the_list_and_save_nothing() {
    let _only = lock(&ONE_AT_A_TIME);
    let padded = "provider              model                  context  max-out  thinking  images\n\
                  Example Organisation  example-private-model  777      7.7K     no        yes   \n";
    for (check, launcher, list) in [
        (
            "opencode_model_lookup",
            "opencode",
            "example-private-model/x\n",
        ),
        (
            "opencode_parent_plugin",
            "opencode",
            "example-private-model/x\n",
        ),
        ("pi_model_lookup", "pi", padded),
        (
            "antigravity_model_lookup",
            "agy",
            "example-private-model\tExample Organisation\n",
        ),
    ] {
        let folder = private_folder().unwrap();
        let program = stub(folder.path().join(launcher), SCRIPTED_LIST);
        std::fs::write(folder.path().join("list"), list).unwrap();
        let (passed, rows) = check_stub(check, &program);
        assert!(passed && has(&rows, "known-format: yes"));
        if check == "opencode_parent_plugin" {
            assert!(has(&rows, "parent-plugin-without-option: started"));
            let off = "parent-plugin-with-project-disable: not-observed";
            assert!(has(&rows, off));
        }
        // Nothing else about the list is printed.
        let known = [
            "platform",
            "version",
            "processes-killed-after-close",
            "extension-without-option",
            "extension-with-no-extensions",
            "parent-plugin-without-option",
            "parent-plugin-with-project-disable",
            "stderr-empty",
            "known-format",
            "version-after",
            "processes-left",
            "outcome",
        ];
        let name = |row: &String| row.split_once(':').unwrap().0.to_owned();
        assert!(rows.iter().all(|row| known.contains(&name(row).as_str())));
        std::fs::write(folder.path().join("list"), "example-private-model\n").unwrap();
        let (passed, rows) = check_stub(check, &program);
        assert!(!passed && has(&rows, "known-format: no"));
    }

    let folder = private_folder().unwrap();
    let claude = stub(folder.path().join("claude"), SCRIPTED_CLAUDE);
    let models = folder.path().join("models");
    std::fs::write(&models, r#"[{"value": "example-private-model"}]"#).unwrap();
    let (passed, rows) = check_stub("claude_model_lookup", &claude);
    assert!(passed && has(&rows, "known-format: yes"));
    for row in [
        "hook-without-option: started",
        "mcp-without-option: started",
        "hook-with-safe-mode: not-observed",
        "mcp-with-safe-mode: not-observed",
    ] {
        assert!(has(&rows, row));
    }
    std::fs::write(&models, r#"[{"value": ["example-private-model"]}]"#).unwrap();
    let (passed, rows) = check_stub("claude_model_lookup", &claude);
    assert!(!passed && has(&rows, "known-format: no"));
    assert!(log_lines(&claude, "prompt").is_empty());
}

/// Only a clear rejection or "ignored" is an answer. Any other mention of the option, or a
/// stderr line that the transport's log cut short, is inconclusive, never
/// `accepted-not-reported`. The transport drops lines over its size limit without logging
/// them, so this check can't notice those.
pub(super) fn unclear_autocompact_mentions_are_inconclusive() {
    let _only = lock(&ONE_AT_A_TIME);
    let late = format!("{} --autocompact is ignored\n", "x ".repeat(300));
    let check = |stderr: &str, status: &str, exits: bool, mentioned: &str, result: &str| {
        let folder = private_folder().unwrap();
        let file = |name: &str, text: &str| std::fs::write(folder.path().join(name), text);
        let claude = stub(folder.path().join("claude"), SCRIPTED_CLAUDE);
        file("models", "[]").unwrap();
        file("stderr", stderr).unwrap();
        file("status", status).unwrap();
        if exits {
            file("exits", "").unwrap();
        }
        let (passed, rows) = check_stub("claude_autocompact_option", &claude);
        assert!(has(&rows, &format!("autocompact-on-stderr: {mentioned}")));
        let found = has(&rows, &format!("autocompact: {result}"));
        assert!(found, "expected {result}");
        // A session that didn't start passes only if a clear rejection explains it.
        assert_eq!(passed, !exits || result == "rejected");
        let prompts = log_lines(&claude, "prompt").len();
        assert_eq!(prompts, usize::from(!exits));
    };
    let accepted = "accepted-not-reported";
    check("", "", false, "no", accepted);
    check("warning: something else\n", "", false, "no", accepted);
    let unclear = "warning: --autocompact has no effect here\n";
    check(unclear, "", false, "yes", "inconclusive");
    let ignored = "warning: --autocompact is ignored\n";
    check(ignored, "", false, "yes", "reported-ignored");
    let rejected = "error: unknown option '--autocompact'\n";
    check(rejected, "", true, "yes", "rejected");
    let unrelated = "error: see the help for --autocompact\n";
    check(unrelated, "", true, "yes", "inconclusive");
    check(&late, "", false, "unknown", "inconclusive");
    // The same rules apply to sentences in Claude's own frames.
    check("", ignored, false, "no", "reported-ignored");
    check("", unclear, false, "no", "inconclusive");
}

/// Every process has updates off, even `--version`. Without working full access in the
/// main session, nothing shows what it does for a subagent.
pub(super) fn opencode_subagent_results_need_full_access_in_the_main_session() {
    let _only = lock(&ONE_AT_A_TIME);
    for (works, main, subagent, prompts) in [
        (false, "not-covered", "not-proven", 3),
        (true, "covered", "not-covered", 4),
    ] {
        let folder = private_folder().unwrap();
        let opencode = stub(folder.path().join("opencode"), SCRIPTED_OPENCODE);
        if works {
            std::fs::write(folder.path().join("setting-works"), "").unwrap();
        }
        let (passed, rows) = check_stub("opencode_subagent_permissions", &opencode);
        assert!(passed, "the scripted check failed");
        let results: Vec<_> = rows
            .iter()
            .filter_map(|row| row.strip_prefix("full-access: "))
            .collect();
        assert_eq!(results.last(), Some(&subagent));
        assert_eq!(results, [main, subagent]);
        assert!(has(&rows, "default-read-request: forwarded-from-child"));
        assert_eq!(
            log_lines(&opencode, "request session/prompt").len(),
            prompts
        );
        let answers = log_lines(&opencode, "answer ");
        assert!(answers.iter().all(|answer| answer == "cancelled"));
        let updates = log_lines(&opencode, "updates ");
        assert!(updates.iter().all(|updates| updates == "off"));
    }
}

/// The adapter answers some requests itself, so the check never gets to refuse them. Any
/// such request means that something still asked.
pub(super) fn requests_the_adapter_refuses_rule_out_full_access() {
    let _only = lock(&ONE_AT_A_TIME);
    for (hidden, refused, result) in [(false, "none", "covered"), (true, "one", "not-proven")] {
        let folder = private_folder().unwrap();
        let opencode = stub(folder.path().join("opencode"), SCRIPTED_OPENCODE);
        std::fs::write(folder.path().join("setting-works"), "").unwrap();
        if hidden {
            std::fs::write(folder.path().join("hidden-request"), "").unwrap();
        }
        let (passed, rows) = check_stub("opencode_full_access", &opencode);
        assert!(passed, "the scripted check failed");
        assert!(has(&rows, "default-refused-by-adapter: none"));
        let row = format!("full-access-refused-by-adapter: {refused}");
        assert!(has(&rows, &row), "expected {refused}");
        assert!(has(&rows, &format!("full-access: {result}")));
        let codes = log_lines(&opencode, "refused ");
        assert!(codes.iter().all(|code| code == "-32601"));
        assert_eq!(codes.len(), usize::from(hidden));
    }
}

/// The check's setting, written out again so that changing it by mistake fails a test.
const ALLOW_ALL: &str = r#"{"permissions":[{"action":"*","resource":"*","effect":"allow"}]}"#;

/// Each scene's results for the main session, then the subagent. A subagent is tried only
/// if the setting works in the main session, and the setting only if its control asks.
pub(super) fn config_access_needs_each_sessions_own_read_without_asking() {
    let _only = lock(&ONE_AT_A_TIME);
    let scenes: [(&str, &[&str], usize); 9] = [
        ("works", &["covered", "covered"], 4),
        ("ignored", &["not-covered"], 2),
        ("main-only", &["covered", "not-covered"], 4),
        // The main session reads the file itself, or the subagent uses a shell command,
        // which never asks. Either way, the value is returned and nothing asks.
        ("main-reads", &["covered", "not-proven"], 4),
        ("child-shell", &["covered", "not-proven"], 4),
        ("main-shell", &["not-proven"], 2),
        ("hidden", &["not-proven"], 2),
        ("child-hidden", &["covered", "not-proven"], 4),
        ("never-asks", &["not-proven"], 1),
    ];
    let mut wrong = Vec::new();
    for (scene, expected, prompts) in scenes {
        let folder = private_folder().unwrap();
        let opencode = stub(folder.path().join("opencode"), SCRIPTED_OPENCODE);
        std::fs::write(folder.path().join("scene"), scene).unwrap();
        let (passed, rows) = check_stub("opencode_full_access_with_config", &opencode);
        assert!(passed, "the scripted check failed");
        assert!(has(&rows, "candidate: config-content-allow-all"));
        let results: Vec<_> = rows
            .iter()
            .filter_map(|row| row.strip_prefix("full-access: "))
            .collect();
        let sent = log_lines(&opencode, "request session/prompt").len();
        if results != expected || sent != prompts {
            wrong.push(scene);
        }
        // The setting reaches only the runs that test it: never a control or a version
        // check. Each run starts one process.
        let mut runs = vec!["unset"];
        runs.extend((0..sent).map(|run| if run % 2 == 1 { ALLOW_ALL } else { "unset" }));
        runs.push("unset");
        assert!(
            log_lines(&opencode, "config ") == runs,
            "{scene}: the setting's runs"
        );
        // With the profile's setting too, a result wouldn't show which one worked.
        let profile = log_lines(&opencode, "profile ");
        assert!(profile.is_empty(), "{scene}: the profile's setting is on");
        let updates = log_lines(&opencode, "updates ");
        assert!(updates.iter().all(|updates| updates == "off"));
        let answers = log_lines(&opencode, "answer ");
        assert!(answers.iter().all(|answer| answer == "cancelled"));
        let refused = log_lines(&opencode, "refused ");
        assert!(refused.iter().all(|code| code == "-32601"));
        assert_eq!(refused.len(), usize::from(scene.ends_with("hidden")));
    }
    assert!(wrong.is_empty(), "wrong results for {wrong:?}");
}

/// Only a missing capability is `not-advertised`, and only a missed deadline is
/// `no-answer-before-deadline`.
pub(super) fn crashes_are_not_missing_features_or_timeouts() {
    let _only = lock(&ONE_AT_A_TIME);
    for (file, made_up) in [
        ("exits-early", "session-failed"),
        ("no-restore", "not-advertised"),
    ] {
        let folder = private_folder().unwrap();
        let opencode = stub(folder.path().join("opencode"), SCRIPTED_OPENCODE);
        std::fs::write(folder.path().join(file), "").unwrap();
        let (_, rows) = check_stub("opencode_controls_and_resume", &opencode);
        let row = format!("resume-made-up-id: {made_up}");
        assert!(has(&rows, &row), "expected {made_up}");
    }

    let folder = private_folder().unwrap();
    let codex = stub(folder.path().join("codex"), SCRIPTED_CODEX);
    std::fs::write(folder.path().join("exits-in-turn"), "").unwrap();
    let (passed, rows) = check_stub("codex_thread_model_and_effort", &codex);
    assert!(!passed, "a crash passed");
    assert!(
        has(&rows, "stopped: session-failed"),
        "a Codex crash had another label"
    );
}

/// The made-up ID is tried in its own new folder, and no prompt is ever sent.
pub(super) fn the_opencode_resume_check_keeps_the_made_up_id_apart() {
    let _only = lock(&ONE_AT_A_TIME);
    let folder = private_folder().unwrap();
    let opencode = stub(folder.path().join("opencode"), SCRIPTED_OPENCODE);
    let (passed, rows) = check_stub("opencode_controls_and_resume", &opencode);
    assert!(passed, "the scripted check failed");
    for row in [
        "resume-made-up-id: rejected",
        "resume-without-turn: passed",
        "load-same-session: passed",
        "model-config-option: offered",
        "effort-config-option: not-advertised",
    ] {
        assert!(has(&rows, row));
    }
    let processes = log_lines(&opencode, "process ");
    let processes: Vec<_> = processes
        .iter()
        .filter_map(|p| p.rsplit_once(' '))
        .collect();
    // The made-up ID, the new session, and its resume and load.
    let [made_up, new, resume, load] = processes[..] else {
        panic!("unexpected processes");
    };
    // A failure must not print a folder, so no path is compared with `assert_ne!`.
    assert!(
        made_up.0 != new.0,
        "the made-up ID shared the session's folder"
    );
    assert!(new.0 == resume.0 && new.0 == load.0);
    assert!(processes.iter().all(|(_, files)| *files == "0"));
    assert!(log_lines(&opencode, "request session/prompt").is_empty());
    let updates = log_lines(&opencode, "updates ");
    // Every process, including both version checks.
    assert!(updates.len() == 6 && updates.iter().all(|updates| updates == "off"));
}
