//! Tests of the privacy, format, result, environment and process rules. None starts an
//! agent CLI. `offline_checks` runs the whole checks against stubs.

use std::collections::HashSet;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use agent_link::agent::RpcLaunch;
use agent_link::env::EnvPolicy;
use agent_link::rpc::{RpcChild, RpcEvent, RpcSpawnSpec};
use agent_link::shell::login_shell;
use serde_json::{Value, json};

use super::acp::{ReadTurn, access_result, config_result, permission_options, turn_end};
use super::claude::{
    AUTOCOMPACT, CUT, IGNORED, REJECTED, STDERR_MENTIONS, StderrWords, UNCLEAR, autocompact_result,
    claude_sign_in, mention, mentions, reported_windows,
};
use super::codex::{Baseline, codex_choices, codex_sign_in, compare, toml_text};
use super::formats::{Table, claude_response_fits, codex_pages_fit};
use super::output::{Check, Label};
use super::processes::{Processes, lock};
use super::run::{
    Agent, BASE_ENV, ONE_AT_A_TIME, Output, Run, SPARE, child_env, next_frame, parse_version,
    private_folder, real, require_opt_in, run_command,
};
use super::sandbox::{
    PROVIDER_SETTING, SETTINGS_FILE, STUB_PASSED, key_result, proven_limits, write_provider_setting,
};

/// Made-up private values that stubs print. Nothing a check prints may contain any of them.
const PRIVATE: &[&str] = &[
    "person@example.com",
    "0b5cb6a4-3f2e-4e8a-9d55-0c1b2a3d4e5f",
    "/Users/example/secret-project",
    "sk-example-0123456789abcdef",
    "Example Organisation",
    "example-private-model",
    "example-private-key-name",
];

pub(super) fn assert_private_values_hidden(text: &str) {
    for private in PRIVATE {
        assert!(!text.contains(private), "a private value was kept");
        for word in private
            .split(['@', '/', ' ', '.'])
            .filter(|w| w.len() > 5 && *w != "example")
        {
            assert!(!text.contains(word), "part of a private value was kept");
        }
    }
}

/// A changed field makes the whole response unreadable.
fn changed(json: &Value, pointer: &str, value: Value) -> Value {
    let mut json = json.clone();
    *json.pointer_mut(pointer).unwrap() = value;
    json
}

fn without(json: &Value, pointer: &str, key: &str) -> Value {
    let mut json = json.clone();
    let object = json.pointer_mut(pointer).unwrap().as_object_mut().unwrap();
    assert!(object.remove(key).is_some());
    json
}

pub(super) fn json_formats_need_the_known_fields_and_types() {
    let claude = json!({"type": "control_response", "response": {"subtype": "success",
    "request_id": "x", "response": {"other": 1, "models": [
        {"value": "x", "supportsEffort": true, "supportedEffortLevels": ["x"], "other": 1},
        {"value": "x", "resolvedModel": null, "displayName": null, "description": null},
    ]}}});
    assert!(claude_response_fits(&claude));
    let model = "/response/response/models/0";
    for (pointer, value) in [
        ("/type", json!("result")),
        ("/response/subtype", json!("error")),
        ("/response/response/models", json!([])),
        ("/response/response/models", json!({})),
        ("/response/response/models", Value::Null),
        ("/response/response/models/1", json!("x")),
        ("/response/response/models/0/value", json!("")),
        ("/response/response/models/0/value", Value::Null),
        ("/response/response/models/0/supportsEffort", json!("yes")),
        (
            "/response/response/models/0/supportedEffortLevels",
            json!("x"),
        ),
        (
            "/response/response/models/0/supportedEffortLevels",
            json!([null]),
        ),
        ("/response/response/models/1/resolvedModel", json!(1)),
        ("/response/response/models/1/displayName", json!([])),
        ("/response/response/models/1/description", json!(false)),
    ] {
        let found = claude_response_fits(&changed(&claude, pointer, value));
        assert!(!found, "a changed field fitted: {pointer}");
    }
    assert!(!claude_response_fits(&without(&claude, model, "value")));
    assert!(claude_response_fits(&without(
        &claude,
        model,
        "supportsEffort"
    )));
    let levels = without(&claude, model, "supportedEffortLevels");
    assert!(claude_response_fits(&levels));

    let codex = json!([
        {"data": [{"id": "x", "model": "x", "displayName": "x", "description": "x",
            "hidden": false, "isDefault": true, "defaultReasoningEffort": "x", "other": 1,
            "supportedReasoningEfforts": [{"reasoningEffort": "x", "description": "x"}]}],
            "nextCursor": "x"},
        {"data": [{"model": "x", "supportedReasoningEfforts": null}], "nextCursor": null},
    ]);
    let fits = |pages: &Value| codex_pages_fit(pages.as_array().unwrap());
    assert!(fits(&codex));
    for (pointer, value) in [
        ("/0", json!([])),
        ("/0/data", Value::Null),
        ("/0/data", json!({})),
        ("/0/data/0", json!("x")),
        ("/0/data/0/id", json!(1)),
        ("/0/data/0/model", json!("")),
        ("/0/data/0/displayName", json!(1)),
        ("/0/data/0/description", json!([])),
        ("/0/data/0/hidden", json!("no")),
        ("/0/data/0/isDefault", json!(1)),
        ("/0/data/0/defaultReasoningEffort", json!("")),
        ("/0/data/0/supportedReasoningEfforts", json!(["x"])),
        (
            "/0/data/0/supportedReasoningEfforts/0/reasoningEffort",
            Value::Null,
        ),
        (
            "/0/data/0/supportedReasoningEfforts/0/description",
            json!(1),
        ),
        ("/0/nextCursor", Value::Null),
        ("/0/nextCursor", json!("")),
        ("/0/nextCursor", json!(1)),
        ("/1/data/0/model", Value::Null),
        ("/1/nextCursor", json!("x")),
    ] {
        let found = fits(&changed(&codex, pointer, value));
        assert!(!found, "a changed field fitted: {pointer}");
    }
    assert!(!fits(&without(&codex, "/1", "nextCursor")));
    assert!(!fits(&without(&codex, "/1", "data")));
    assert!(!fits(&json!([])));
    assert!(!fits(&json!([{"data": [], "nextCursor": null}])));
}

pub(super) fn text_formats_need_the_exact_separators_and_columns() {
    let padded = "provider  model   context  max-out  thinking  images\n\
                  one       long-a  777      7.7K     yes       no    \n\
                  longer-b  two     7.7M     77K      no        yes   \n";
    for (table, text) in [
        (Table::Padded, padded),
        (Table::Slash, "one/two\nlonger/a/b\n"),
        (Table::Tab, "one\tTwo words\nthree\tFour\n"),
    ] {
        assert!(table.fits(text));
        // A different format is refused, never guessed.
        for other in [
            String::new(),
            "\n".into(),
            text.trim_end().into(),
            text.replace('\n', "\r\n"),
            format!("{text}\n"),
            format!("\n{text}"),
            format!("no separator\n{text}"),
            format!("{text}no separator\n"),
            format!("\x1b[1m{text}"),
            text.replacen("one", "\x1b[1mone", 1),
        ] {
            assert!(!table.fits(&other), "another format fitted");
        }
    }
    // Only a model's name can hold more slashes. Tabs can't be anywhere else.
    for (table, text) in [
        (Table::Slash, "/two\n"),
        (Table::Slash, "one/\n"),
        (Table::Slash, "one/\tTwo\n"),
        (Table::Tab, "\tTwo\n"),
        (Table::Tab, "one\t \n"),
        (Table::Tab, "one\tTwo\tThree\n"),
    ] {
        assert!(!table.fits(text), "another format fitted");
    }
    let header = padded.split_inclusive('\n').next().unwrap();
    assert!(!Table::Padded.fits(header), "a list without models fitted");
    for (from, to) in [
        // Another header, width, padding or separator.
        ("context", "window "),
        ("longer-b  two ", "longer-b two  "),
        ("long-a  777", "long-abc  777"),
        ("no    \n", "no\n"),
        ("no    \n", "no     \n"),
        // Another kind of value.
        ("one ", "    "),
        ("777 ", "x   "),
        ("777 ", "7.  "),
        ("777 ", ".7  "),
        ("7.7K", "7KM "),
        ("7.7M", "7.7G"),
        ("yes ", "true"),
    ] {
        let other = padded.replacen(from, to, 1);
        assert!(other != padded && !Table::Padded.fits(&other));
    }
}

/// The saved samples are made up, so a check of their format is all that they can have in
/// common with real output. Every name starts with `made-up` (or `Made-up`).
pub(super) fn saved_model_samples_are_made_up_and_fit_their_formats() {
    let read = |name: &str| {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model-lookup");
        std::fs::read_to_string(folder.join(name)).unwrap()
    };
    let claude: Value = serde_json::from_str(&read("claude-2.1.332.json")).unwrap();
    assert!(claude_response_fits(&claude));
    let codex: Value = serde_json::from_str(&read("codex-0.172.0.json")).unwrap();
    assert!(codex_pages_fit(codex.as_array().unwrap()));
    for (name, table) in [
        ("opencode-2.4.2.txt", Table::Slash),
        ("pi-1.7.0.txt", Table::Padded),
        ("antigravity-1.5.20.txt", Table::Tab),
    ] {
        let text = read(name);
        assert!(table.fits(&text), "a saved sample doesn't fit its format");
        let rows = text
            .lines()
            .skip(usize::from(matches!(table, Table::Padded)));
        let names = rows.flat_map(|row| match table {
            Table::Slash => row.split('/').collect::<Vec<_>>(),
            Table::Tab => row.split('\t').collect(),
            Table::Padded => row.split("  ").take(2).collect(),
        });
        let made_up = |name: &str| name.to_lowercase().trim_start().starts_with("made-up");
        assert!(names.into_iter().all(made_up), "a name isn't made up");
    }

    // In JSON, only fixed protocol words and the public effort words aren't made up.
    const FIXED: &[&str] = &[
        "control_response",
        "success",
        "none",
        "minimal",
        "low",
        "medium",
        "high",
        "xhigh",
        "max",
        "ultra",
    ];
    fn made_up(value: &Value) -> bool {
        match value {
            Value::String(s) => {
                FIXED.contains(&s.as_str()) || s.to_lowercase().starts_with("made-up")
            }
            Value::Array(items) => items.iter().all(made_up),
            Value::Object(map) => map.values().all(made_up),
            Value::Number(_) => false,
            Value::Null | Value::Bool(_) => true,
        }
    }
    assert!(made_up(&claude) && made_up(&codex), "a name isn't made up");
}

pub(super) fn sign_in_results_use_only_fixed_text() {
    let output = |success, stdout: &str| Output {
        success,
        stdout: stdout.into(),
        stderr: String::new(),
    };
    let signed_in = json!({"loggedIn": true, "authMethod": "claude.ai",
        "email": "person@example.com", "orgName": "Example Organisation"});
    let private_method = json!({"loggedIn": true, "authMethod": "Example Organisation"});
    let cases = [
        (
            true,
            signed_in.to_string(),
            (Label::SignedIn, Label::AuthClaudeAi),
        ),
        (
            true,
            private_method.to_string(),
            (Label::SignedIn, Label::Unknown),
        ),
        (
            false,
            json!({"loggedIn": false, "authMethod": "none"}).to_string(),
            (Label::NotSignedIn, Label::AuthNone),
        ),
        (
            true,
            "person@example.com".into(),
            (Label::Unknown, Label::Unknown),
        ),
        (true, "{}".into(), (Label::Unknown, Label::Unknown)),
    ];
    for (success, text, expected) in cases {
        assert_eq!(claude_sign_in(&output(success, &text)), expected);
    }

    let fixed = |text: &str| codex_sign_in(text).map(|(fixed, _, _)| *fixed);
    assert_eq!(
        fixed("warning: something else\nLogged in using ChatGPT\n"),
        Some("Logged in using ChatGPT")
    );
    assert_eq!(
        fixed("API key configured - sk-example-0123456789abcdef"),
        Some("API key configured - ")
    );
    assert_eq!(fixed("Not logged in"), Some("Not logged in"));
    assert_eq!(fixed("Logged in using ChatGPT (person@example.com)"), None);
    assert_eq!(fixed("Logged in using Example Organisation"), None);
}

/// Every value that Codex could report must be different, or its label would be a guess.
pub(super) fn codex_choices_differ_from_the_baseline_defaults_and_each_other() {
    let model = |name: &str, hidden: bool, default: bool, effort: &str| {
        json!({"model": name, "hidden": hidden, "isDefault": default,
            "defaultReasoningEffort": effort, "supportedReasoningEfforts": [
                {"reasoningEffort": "effort-a"}, {"reasoningEffort": "effort-b"},
                {"reasoningEffort": "effort-c"}, {"reasoningEffort": "effort-d"}]})
    };
    let page = |models: &[Value]| vec![json!({"data": models, "nextCursor": null})];
    let baseline = |model: &str, effort: Option<&str>| Baseline {
        model: model.into(),
        effort: effort.map(Into::into),
    };
    let pages = page(&[
        model("hidden", true, false, "effort-b"),
        model("default", false, true, "effort-b"),
        model("one", false, false, "effort-b"),
        model("two", false, false, "effort-b"),
        model("three", false, false, "effort-b"),
    ]);
    // The user's own model and effort would otherwise be the first choice.
    let (a, b) = codex_choices(&pages, &baseline("one", Some("effort-a"))).unwrap();
    assert_eq!((a.model.as_str(), a.effort.as_str()), ("two", "effort-c"));
    assert_eq!((b.model.as_str(), b.effort.as_str()), ("three", "effort-d"));
    // No configured effort: only the defaults are skipped.
    let (a, b) = codex_choices(&pages, &baseline("default", None)).unwrap();
    assert_eq!((a.model.as_str(), a.effort.as_str()), ("one", "effort-a"));
    assert_eq!((b.model.as_str(), b.effort.as_str()), ("two", "effort-c"));
    // Neither choice may be the other model's default effort.
    let pages = page(&[
        model("default", false, true, "effort-b"),
        model("one", false, false, "effort-a"),
        model("two", false, false, "effort-c"),
    ]);
    let found = codex_choices(&pages, &baseline("default", Some("effort-b")));
    assert!(found.is_none(), "a default effort was chosen");
    // Too few models or efforts.
    let pages = page(&[
        model("default", false, true, "effort-b"),
        model("one", false, false, "effort-b"),
        model("two", false, false, "effort-b"),
    ]);
    assert!(codex_choices(&pages, &baseline("one", None)).is_none());
    assert!(toml_text("example-1.2:fast").is_ok());
    assert!(toml_text("bad\"name").is_err());
}

pub(super) fn codex_values_have_their_own_labels() {
    let label = |reported: Value, baseline| compare(&reported, "new", Some("saved"), baseline);
    assert_eq!(label(json!("new"), Some("user")), Label::Matched);
    assert_eq!(label(json!("saved"), Some("user")), Label::KeptSaved);
    assert_eq!(label(json!("user"), Some("user")), Label::Baseline);
    assert_eq!(label(json!("other"), Some("user")), Label::Different);
    assert_eq!(label(Value::Null, Some("user")), Label::Missing);
    // A thread without `-c` values can also report no effort.
    assert_eq!(label(Value::Null, None), Label::Baseline);
    assert_eq!(label(json!("new"), None), Label::Matched);
}

pub(super) fn autocompact_reports_are_read_without_keeping_text() {
    let mut windows = Vec::new();
    let frame = json!({"settings": {"autoCompactWindow": 777_777, "auto_compact_threshold": 5},
        "slash_commands": ["autocompact"], "context_window": 1});
    reported_windows(&frame, &mut windows);
    assert_eq!(windows, [777_777]);
    assert_eq!(mentions(&frame), 0);
    let message = |text: &str| mentions(&json!({"other": [{"message": text}]}));
    assert_eq!(message("The --autocompact option is ignored."), IGNORED);
    assert_eq!(message("The auto-compact window is smaller."), UNCLEAR);

    assert_eq!(mention("warning: something else is ignored"), 0);
    for (text, expected) in [
        ("warning: --autocompact is ignored", IGNORED),
        ("Ignoring --autocompact", IGNORED),
        (
            "--autocompact isn't supported here and will be ignored",
            IGNORED,
        ),
        ("error: unknown option '--autocompact'", REJECTED),
        (
            "error: option '--autocompact <auto|tokens>' argument '1' is invalid.",
            REJECTED,
        ),
        // None of these is a plain answer about this option.
        ("see the help for --autocompact", UNCLEAR),
        ("--autocompact has no effect here", UNCLEAR),
        ("--autocompact isn't supported here", UNCLEAR),
        ("--autocompact is not ignored", UNCLEAR),
        ("--autocompact won't be ignored", UNCLEAR),
        ("--autocompact won’t be ignored", UNCLEAR),
        ("--autocompact is no longer ignored", UNCLEAR),
        ("--autocompact may be ignored", UNCLEAR),
        ("--autocompact is ignored if a window is set", UNCLEAR),
        ("--autocompact is not invalid", UNCLEAR),
        ("invalid value; --autocompact is ignored", UNCLEAR),
        ("autoCompactWindow in the settings is invalid", UNCLEAR),
        ("auto-compact is ignored", UNCLEAR),
        ("--autocompact-threshold is ignored", UNCLEAR),
    ] {
        assert_eq!(mention(text), expected, "{text}");
    }

    let result = autocompact_result;
    assert_eq!(result(0, &[]), Label::AcceptedNotReported);
    assert_eq!(result(0, &[AUTOCOMPACT]), Label::ReportedSame);
    assert_eq!(result(0, &[AUTOCOMPACT, 1]), Label::ReportedDifferent);
    assert_eq!(result(REJECTED, &[]), Label::Rejected);
    assert_eq!(result(IGNORED, &[AUTOCOMPACT]), Label::ReportedIgnored);
    for unclear in [
        CUT,
        CUT | IGNORED,
        UNCLEAR,
        UNCLEAR | IGNORED,
        UNCLEAR | REJECTED,
        IGNORED | REJECTED,
    ] {
        for windows in [&[][..], &[AUTOCOMPACT], &[1]] {
            assert_eq!(result(unclear, windows), Label::Inconclusive);
        }
    }
}

pub(super) fn permission_options_use_only_known_kinds() {
    let request = json!({"options": [
        {"optionId": "example-private-model", "kind": "allow_once", "name": "x"},
        {"kind": "allow_always"}, {"kind": "reject_once"}, {"kind": "Example Organisation"},
    ]});
    assert_eq!(
        permission_options(&request),
        [
            Label::OptionAllowOnce,
            Label::OptionAllowAlways,
            Label::OptionRejectOnce,
            Label::Other
        ]
    );
    assert!(permission_options(&json!({})).is_empty());
}

/// Only `end_turn` counts as completed. Other text is never printed.
pub(super) fn turns_that_end_early_are_not_completed() {
    for (reason, expected) in [
        (json!("end_turn"), Label::Completed),
        (json!("max_tokens"), Label::StopMaxTokens),
        (json!("max_turn_requests"), Label::StopMaxTurnRequests),
        (json!("refusal"), Label::StopRefusal),
        (json!("cancelled"), Label::StopCancelled),
        (json!("example-private-model"), Label::StopOther),
        (Value::Null, Label::StopOther),
    ] {
        assert_eq!(turn_end(&json!({"stopReason": reason})), expected);
    }
    assert_eq!(turn_end(&json!({})), Label::StopOther);
}

/// A read request and a subagent's request for something else are not a subagent's read.
pub(super) fn only_reads_from_the_tested_session_count() {
    let request = |kind: &str, child: bool| {
        let meta = if child {
            json!({"opencode/child-session": "x"})
        } else {
            json!({})
        };
        json!({"toolCall": {"kind": kind, "_meta": meta}, "options": []})
    };
    let turn = |requests: &[(&str, bool)]| {
        let mut turn = ReadTurn::default();
        for (kind, child) in requests {
            turn.note(&request(kind, *child));
        }
        turn
    };
    let child_read = turn(&[("read", true)]);
    let main_read = turn(&[("read", false)]);
    let unrelated = turn(&[("read", false), ("execute", true)]);
    assert_eq!(child_read.read_request(true), Label::ForwardedFromChild);
    assert_eq!(unrelated.read_request(true), Label::ForwardedUnmarked);
    assert_eq!(main_read.read_request(false), Label::Requested);
    assert_eq!(
        turn(&[("execute", true)]).read_request(true),
        Label::NotObserved
    );

    let result = access_result;
    let works = Some(Label::Covered);
    assert_eq!(result(&child_read, &child_read, works), Label::NotCovered);
    assert_eq!(result(&main_read, &main_read, None), Label::NotCovered);
    // Unless the setting works in the main session, a subagent's request shows nothing
    // about it.
    for main in [Label::NotCovered, Label::NotProven, Label::NoAnswer] {
        let subagent = result(&child_read, &child_read, Some(main));
        assert_eq!(subagent, Label::NotProven);
    }
    // Neither run had a subagent's read, so neither shows anything about one.
    assert_eq!(result(&unrelated, &child_read, works), Label::NotProven);
    assert_eq!(result(&child_read, &unrelated, works), Label::NotProven);
    assert_eq!(
        result(&main_read, &turn(&[("edit", false)]), None),
        Label::NotProven
    );

    let mut returned = ReadTurn::default();
    returned.value_returned = true;
    assert_eq!(result(&main_read, &returned, None), Label::Covered);
    // The main session may have read the file itself.
    assert_eq!(result(&child_read, &returned, works), Label::NotProven);
    // A request that the adapter refused itself still means that something asked.
    returned.refused_by_adapter = 1;
    assert_eq!(result(&main_read, &returned, None), Label::NotProven);
    returned.refused_by_adapter = 0;
    // An unrelated request means that full access didn't cover everything.
    returned.note(&request("edit", false));
    assert_eq!(result(&main_read, &returned, None), Label::NotProven);
}

/// A returned value counts only if the tested session's own read call returned it.
pub(super) fn only_a_sessions_own_read_proves_its_access() {
    let mark = |parent: &str, depth: u32| json!({"opencode/child-session": {"id": "c", "parentID": parent, "depth": depth}});
    let (main, child) = (json!({}), mark("s", 1));
    // Each call starts with its kind, then completes without it.
    let turn = |calls: &[(&str, &str, &Value)]| {
        let mut turn = ReadTurn::default();
        for (id, kind, meta) in calls {
            turn.note_update(
                &json!({"sessionUpdate": "tool_call", "toolCallId": id, "kind": kind,
                    "status": "pending", "_meta": meta}),
                "s",
            );
            turn.note_update(
                &json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "_meta": meta,
                    "status": "completed", "content": [{"text": "evidence-sample-value"}]}),
                "s",
            );
        }
        turn.end = Some(Label::Completed);
        turn
    };
    let asked = |child: bool| {
        let meta = if child { mark("s", 1) } else { json!({}) };
        let mut turn = ReadTurn::default();
        turn.note(&json!({"toolCall": {"kind": "read", "_meta": meta}, "options": []}));
        turn
    };
    let (main_asked, child_asked) = (asked(false), asked(true));
    let works = Some(Label::Covered);
    let for_main = |full: &ReadTurn| config_result(&main_asked, full, None);
    let for_child = |full: &ReadTurn| config_result(&child_asked, full, works);

    let start = ("m", "think", &main);
    let read = turn(&[("m", "read", &main)]);
    let subagent = turn(&[start, ("c:1", "read", &child)]);
    assert_eq!(for_main(&read), Label::Covered);
    assert_eq!(for_child(&subagent), Label::Covered);
    // Each session's result needs its own read, and only the subagent's shows its access.
    assert_eq!(for_main(&subagent), Label::NotProven);
    assert_eq!(for_child(&read), Label::NotProven);
    assert_eq!(
        for_main(&turn(&[("m", "execute", &main)])),
        Label::NotProven
    );

    let (other, deeper) = (mark("other", 1), mark("s", 2));
    let unproven: &[&[(&str, &str, &Value)]] = &[
        // The main session didn't start a subagent, or made any other call itself.
        &[("c:1", "read", &child)],
        &[start, ("n", "read", &main), ("c:1", "read", &child)],
        &[start, ("n", "execute", &main), ("c:1", "read", &child)],
        &[start, ("n", "search", &main), ("c:1", "read", &child)],
        // The subagent returned the value without its read tool, or no subagent call did.
        &[start, ("c:1", "execute", &child)],
        &[start, ("c:1", "search", &child)],
        &[start],
        // The mark or the call's ID doesn't fit a subagent of this session.
        &[start, ("c:1", "read", &other)],
        &[start, ("c:1", "read", &deeper)],
        &[start, ("1", "read", &child)],
        // One call has two kinds, or two sessions.
        &[start, ("c:1", "read", &child), ("c:1", "execute", &child)],
        &[start, ("c:1", "execute", &child), ("c:1", "read", &child)],
        &[start, ("c:1", "read", &child), ("c:1", "read", &main)],
        // One call is clear, but another isn't.
        &[start, ("c:1", "read", &child), ("c:2", "read", &deeper)],
    ];
    for (case, calls) in unproven.iter().enumerate() {
        assert_eq!(for_child(&turn(calls)), Label::NotProven, "case {case}");
    }
    // A completed call whose kind was never sent could be any tool.
    let mut unknown = turn(&[start]);
    unknown.note_update(
        &json!({"sessionUpdate": "tool_call_update", "toolCallId": "c:1", "_meta": child,
            "status": "completed", "content": "evidence-sample-value"}),
        "s",
    );
    assert_eq!(for_child(&unknown), Label::NotProven);

    // The turn must end normally, nothing may ask, and each control must have asked.
    for end in [None, Some(Label::StopCancelled), Some(Label::StopRefusal)] {
        let mut cut = turn(&[start, ("c:1", "read", &child)]);
        cut.end = end;
        assert_eq!(for_child(&cut), Label::NotProven);
    }
    let mut hidden = turn(&[start, ("c:1", "read", &child)]);
    hidden.refused_by_adapter = 1;
    assert_eq!(for_child(&hidden), Label::NotProven);
    let none = ReadTurn::default();
    assert_eq!(config_result(&none, &read, None), Label::NotProven);
    assert_eq!(
        config_result(&main_asked, &subagent, works),
        Label::NotProven
    );
    for main in [Label::NotCovered, Label::NotProven] {
        let result = config_result(&child_asked, &subagent, Some(main));
        assert_eq!(result, Label::NotProven);
    }
    assert_eq!(for_main(&asked(false)), Label::NotCovered);
    assert_eq!(for_child(&asked(true)), Label::NotCovered);
}

/// Otherwise, a wait cut short by the limit could report something as not observed, or
/// send a message early.
pub(super) fn waits_that_do_not_fit_stop_the_check() {
    let _only = lock(&ONE_AT_A_TIME);
    let mut run = Run::new(Agent::Claude, "/nonexistent/claude".into()).unwrap();
    run.allow(60);
    let start = Instant::now();
    assert!(run.by(60).unwrap() >= start + Duration::from_secs(60));
    assert!(run.covered(60));
    for seconds in [60 + SPARE + 1, 600] {
        assert_eq!(run.by(seconds).unwrap_err().0, Label::NoAnswer);
    }
    assert!(!run.covered(60));
    // A command gets its whole time limit, or never starts.
    let folder = private_folder().unwrap();
    run.allow(0);
    let refused = run.command(folder.path(), &[], &child_env(Agent::Claude));
    assert!(matches!(refused, Err(stop) if stop.0 == Label::NoAnswer));
    run.allow(60);
    assert!(run.by(30).is_ok() && run.by(30).is_ok() && run.covered(60));
    // More than the limit could have been needed, even though nothing waited that long.
    assert!(run.by(1).is_ok() && !run.covered(60));
}

/// "Not mentioned on stderr" means something only if a mention would be noticed.
pub(super) fn stderr_mentions_of_the_option_are_noticed() {
    let _only = lock(&ONE_AT_A_TIME);
    let _ = log::set_logger(&StderrWords);
    log::set_max_level(log::LevelFilter::Warn);
    let folder = private_folder().unwrap();
    let script = "echo 'warning: --autocompact is ignored' >&2";
    let mut spec = RpcSpawnSpec::new(RpcLaunch::new("/bin/sh", &["-c", script]), folder.path());
    spec.shell = Some("/bin/sh".into());
    spec.trace_stderr = true;
    let (_child, events) = RpcChild::spawn(spec).unwrap();
    let ended = events.recv_timeout(Duration::from_secs(30));
    assert!(matches!(ended, Ok(RpcEvent::Exit { .. })));
    assert_eq!(STDERR_MENTIONS.load(Ordering::Acquire), IGNORED);
}

/// The stub never stops printing frames, so only the deadline can end the loop.
pub(super) fn frames_stop_at_the_deadline_even_if_more_are_waiting() {
    let _only = lock(&ONE_AT_A_TIME);
    let folder = private_folder().unwrap();
    let script = "while :; do echo '{}'; done";
    let mut spec = RpcSpawnSpec::new(RpcLaunch::new("/bin/sh", &["-c", script]), folder.path());
    spec.shell = Some("/bin/sh".into());
    let (_child, events) = RpcChild::spawn(spec).unwrap();
    assert!(matches!(
        next_frame(&events, Instant::now() + Duration::from_secs(30)),
        Ok(Some(_))
    ));
    let by = Instant::now() + Duration::from_millis(300);
    while let Ok(Some(_)) = next_frame(&events, by) {}
    assert!(Instant::now() < by + Duration::from_secs(5));
    assert!(matches!(next_frame(&events, by), Ok(None)));
}

pub(super) fn versions_are_numbers_only() {
    assert_eq!(parse_version("2.1.332 (Claude Code)"), Some([2, 1, 332]));
    assert_eq!(parse_version("codex-cli 0.172.0"), Some([0, 172, 0]));
    assert_eq!(parse_version("opencode v2.4.2\n"), Some([2, 4, 2]));
    assert_eq!(parse_version("person@example.com 1.2"), None);
}

/// Only names are read, never values. Cargo sets many variables for this process, so
/// this fails if anything outside the base list is inherited.
pub(super) fn children_inherit_only_the_base_environment() {
    let _only = lock(&ONE_AT_A_TIME);
    assert!(std::env::vars_os().any(|(name, _)| name == "CARGO_MANIFEST_DIR"));
    let shell_adds = ["PATH", "PWD", "OLDPWD", "SHLVL", "_"];
    for (agent, updates_off) in [
        (Agent::Claude, Some("DISABLE_AUTOUPDATER")),
        (Agent::OpenCode, Some("OPENCODE_DISABLE_AUTOUPDATE")),
        (Agent::Antigravity, Some("AGY_CLI_DISABLE_AUTO_UPDATE")),
        (Agent::Codex, None),
        (Agent::Pi, None),
    ] {
        let names = child_names("/bin/sh", &child_env(agent)).unwrap();
        // A name can be private too, so a failure doesn't print it.
        let expected = |name: &OsString| {
            name.to_str().is_some_and(|name| {
                BASE_ENV.contains(&name) || shell_adds.contains(&name) || updates_off == Some(name)
            })
        };
        assert!(names.iter().all(expected), "an unexpected variable was set");
        assert!(names.iter().any(|name| name == "HOME"));
        let set = |expected: &str| names.iter().any(|name| name == expected);
        assert!(updates_off.is_none_or(set), "updates weren't turned off");
    }
}

/// Variable names in a stub child started like a real CLI. Values are dropped at once.
fn child_names(shell: &str, env: &EnvPolicy) -> Check<Vec<OsString>> {
    let folder = private_folder()?;
    let limit = Duration::from_secs(30);
    let output = run_command(shell, env, &real(&folder)?, &["/usr/bin/env", "-0"], limit)?;
    Ok(output
        .stdout
        .split('\0')
        .filter_map(|entry| Some(entry.split_once('=')?.0.into()))
        .collect())
}

pub(super) fn login_shell_adds_no_agent_session_variables() {
    require_opt_in("login_shell_adds_no_agent_session_variables");
    let _only = lock(&ONE_AT_A_TIME);
    for agent in [Agent::Claude, Agent::Antigravity, Agent::OpenCode] {
        let names = child_names(&login_shell(), &child_env(agent)).unwrap();
        let updates_off = |name: &&str| agent.updates_off().iter().any(|(off, _)| off == name);
        // Anything else in the child comes from the startup files.
        let session = names
            .iter()
            .filter_map(|name| name.to_str())
            .filter(|name| !updates_off(name))
            .filter(|name| {
                ["CLAUDECODE", "AI_AGENT"].contains(name)
                    || ["CLAUDE_", "CODEX_", "OPENCODE_"]
                        .iter()
                        .any(|prefix| name.starts_with(prefix))
            });
        assert_eq!(session.count(), 0, "the child has agent session variables");
        let off = names
            .iter()
            .filter_map(|name| name.to_str())
            .filter(updates_off);
        let expected = agent.updates_off().len();
        assert_eq!(off.count(), expected, "updates weren't turned off");
    }
}

/// A child that starts its own session leaves the first process group, as some CLIs'
/// helper servers do.
pub(super) fn processes_in_other_groups_are_found_and_ended() {
    let _only = lock(&ONE_AT_A_TIME);
    let processes = Processes::follow().unwrap();
    let mut command = Command::new("/usr/bin/perl");
    command
        .args([
            "-MPOSIX",
            "-e",
            "unless (fork) { POSIX::setsid(); sleep 120 } sleep 120",
        ])
        .stdin(Stdio::null())
        .process_group(0);
    let mut child = command.spawn().unwrap();
    let by = Instant::now() + Duration::from_secs(10);
    let groups = || -> HashSet<i32> { processes.running().iter().map(|p| p.group).collect() };
    while groups().len() < 2 {
        assert!(Instant::now() < by, "the second group was not found");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Ending the first process leaves the second running in its own group.
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(processes.running().len(), 1);
    assert_eq!(processes.end_all().ok(), Some(1));
    assert!(processes.running().is_empty());
}

/// Exit code 127 sets every bit, but shells also use it when a program isn't found. Only
/// the file that the stub writes after its last check shows that it finished.
pub(super) fn a_failed_sandbox_stub_proves_nothing() {
    // Another test that follows processes would see these shells as its own.
    let _only = lock(&ONE_AT_A_TIME);
    let folder = private_folder().unwrap();
    let done = folder.path().join("stub-done");
    for script in ["exit 127", "exit 101", "kill -9 $$"] {
        let status = Command::new("/bin/sh").args(["-c", script]).status();
        let code = status.unwrap().code();
        assert!(
            proven_limits(code, &done).is_none(),
            "a failed stub printed rows"
        );
    }
    std::fs::write(&done, "101").unwrap();
    assert!(proven_limits(Some(STUB_PASSED), &done).is_none());
    std::fs::write(&done, STUB_PASSED.to_string()).unwrap();
    let rows = proven_limits(Some(STUB_PASSED), &done).unwrap();
    assert_eq!(rows.len(), 7);
    assert!(rows.iter().all(|(row, label)| {
        let allowed = *row == "sandbox-loopback-allowed";
        *label == if allowed { Label::Yes } else { Label::Blocked }
    }));
    std::fs::write(&done, "0").unwrap();
    let rows = proven_limits(Some(0), &done).unwrap();
    assert!(rows.iter().all(|(_, label)| *label == Label::NotProven));
}

/// A refusal never shows that the key doesn't work: it may not have been checked.
pub(super) fn key_results_claim_only_what_the_sessions_show() {
    use Label::{
        CouldNotRun, NoAnswer, NotProven, RefusedAuthentication as Refused, RefusedOther, Started,
        StartsWithoutKey, WorksOnlyWithKey,
    };
    for (without, with, expected) in [
        (Refused, Refused, NotProven),
        (Refused, Started, WorksOnlyWithKey),
        (RefusedOther, Started, WorksOnlyWithKey),
        (Started, Started, StartsWithoutKey),
        (Started, Refused, NotProven),
        (NoAnswer, Started, NotProven),
        (Refused, NoAnswer, NotProven),
        (CouldNotRun, Started, CouldNotRun),
        (Refused, CouldNotRun, CouldNotRun),
    ] {
        assert_eq!(key_result(without, with), expected);
    }
}

/// The setting can only go in a new temporary home, where it is the only thing.
pub(super) fn the_provider_setting_is_only_written_to_an_empty_temporary_home() {
    let (home, outside) = (private_folder().unwrap(), private_folder().unwrap());
    let (root, real_home) = (real(&home).unwrap(), real(&outside).unwrap());
    write_provider_setting(&root, &real_home).unwrap();
    let mut found = Vec::new();
    let mut folders = vec![root.clone()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                found.push(path);
            }
        }
    }
    assert!(found == [root.join(SETTINGS_FILE)], "an unexpected file");
    assert_eq!(
        std::fs::read_to_string(&found[0]).unwrap(),
        PROVIDER_SETTING
    );
    assert_eq!(SETTINGS_FILE, ".gemini/antigravity-cli/settings.json");
    assert_eq!(PROVIDER_SETTING.trim(), r#"{"modelProvider":"gemini"}"#);

    // Not into a home that already holds something, the real home or a folder inside it.
    assert!(write_provider_setting(&root, &real_home).is_err());
    assert!(write_provider_setting(&real_home, &real_home).is_err());
    let inside = real_home.join("inside");
    std::fs::create_dir(&inside).unwrap();
    assert!(write_provider_setting(&inside, &real_home).is_err());
    let other = private_folder().unwrap();
    let other = real(&other).unwrap();
    assert!(write_provider_setting(&other, &other.join("home")).is_err());
    assert!(!inside.join(".gemini").exists() && !other.join(".gemini").exists());
}
