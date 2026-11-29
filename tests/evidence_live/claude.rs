//! Claude checks: model lookup, resumed session IDs, `--autocompact` and sign-in status.

use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use agent_link::agent::{Permissions, RpcLaunch};
use agent_link::claude::{self, ClaudeSession};
use agent_link::portable::{CompletionStatus, EventKind};
use agent_link::rpc::{RpcChild, RpcSpawnSpec, RpcUtf8Mode};
use serde_json::{Value, json};

use super::formats::{claude_response_fits, report_format};
use super::output::{Check, Label, Stop, save_sign_in_sample, say};
use super::run::{
    Agent, CLOSE, COMMAND, Output, PROMPT, REQUEST, Run, TOUCH, appears, child_env, live,
    next_frame, private_folder, real,
};

/// The longest each of these steps can take, in seconds.
const TURN: u64 = 120;
/// How long a lookup's marker hook and MCP server get to start.
const MARKERS: u64 = 5;
/// How long to send nothing after a resumed process is ready.
const QUIET: u64 = 15;
/// For the stderr reader to catch up.
const CATCH_UP: u64 = 1;

fn claude_launch(extra: &[&str]) -> RpcLaunch {
    let mut launch = claude::launch(&Permissions::Unattended, false);
    launch.args.extend(extra.iter().map(|a| (*a).into()));
    launch
}

fn claude_open(
    run: &Run,
    spec: RpcSpawnSpec,
    resume: Option<String>,
) -> Check<(ClaudeSession, claude::Events, Value)> {
    let (session, events) = ClaudeSession::spawn(spec, claude::Limits::default(), resume)
        .map_err(|_| Stop(Label::StartFailed))?;
    let deadline = run.by(REQUEST)?;
    let ticket = session
        .initialize(deadline)
        .map_err(|_| Stop(Label::StartFailed))?;
    match ticket.wait_until(deadline).as_deref() {
        Some(claude::Outcome::Response(response)) if session.snapshot().initialized => {
            let response = response.clone();
            Ok((session, events, response))
        }
        Some(_) => Err(Stop(Label::EndedBeforeReady)),
        None => Err(Stop(Label::NoAnswer)),
    }
}

/// Sends one prompt and passes every event to `each` until the turn ends.
fn claude_turn(
    run: &Run,
    session: &ClaudeSession,
    events: &claude::Events,
    mut each: impl FnMut(&Value),
) -> Check<()> {
    let deadline = run.by(TURN)?;
    session
        .send(PROMPT, None, deadline)
        .map_err(|_| Stop(Label::SessionFailed))?;
    while Instant::now() < deadline {
        let Some(event) = events.recv_until(deadline) else {
            break;
        };
        if let Some(native) = &event.native {
            each(native);
        }
        if let EventKind::TurnCompleted { status } = event.portable.kind {
            return if status == CompletionStatus::Completed {
                Ok(())
            } else {
                Err(Stop(Label::SessionFailed))
            };
        }
    }
    Err(Stop(if session.failure().is_some() {
        Label::SessionFailed
    } else {
        Label::NoAnswer
    }))
}

pub(super) fn claude_model_lookup() {
    let limit = 2 * (REQUEST + MARKERS + CLOSE);
    live("claude_model_lookup", Agent::Claude, limit, |run| {
        // The marker hook and MCP server show what each kind of lookup starts.
        for (isolated, hook_row, mcp_row) in [
            (false, "hook-without-option", "mcp-without-option"),
            (true, "hook-with-safe-mode", "mcp-with-safe-mode"),
        ] {
            let folder = private_folder()?;
            let cwd = real(&folder)?;
            let (hook, mcp) = (cwd.join("hook-started"), cwd.join("mcp-started"));
            let command = format!("{TOUCH} '{}'", hook.display());
            let settings = json!({"hooks": {"SessionStart": [
                {"hooks": [{"type": "command", "command": command}]}
            ]}})
            .to_string();
            let servers = json!({"mcpServers": {
                "evidence": {"command": TOUCH, "args": [mcp]}
            }})
            .to_string();
            let mut args = vec!["--settings", &settings, "--mcp-config", &servers];
            if isolated {
                args.insert(0, "--safe-mode");
            }
            let mut spec = run.spec(claude_launch(&args), &cwd);
            if isolated {
                // Documented: "skip writing prompt history and session transcripts".
                spec.env.set("CLAUDE_CODE_SKIP_PROMPT_HISTORY", "1");
            }
            let (session, _events, response) = claude_open(run, spec, None)?;
            say("initialize", Label::Ready);
            let by = run.by(MARKERS)?;
            say(hook_row, appears(&hook, by));
            say(mcp_row, appears(&mcp, by));
            drop(session);
            run.finish_process()?;
            report_format(claude_response_fits(&response))?;
        }
        Ok(())
    });
}

fn frame_kind(frame: &Value) -> Label {
    match (frame["type"].as_str(), frame["subtype"].as_str()) {
        (Some("control_response"), _) => Label::ControlResponse,
        (Some("system"), Some("init")) => Label::SystemInit,
        (Some("system"), Some("status")) => Label::SystemStatus,
        (Some("system"), Some("session_state_changed")) => Label::SystemState,
        (Some("system"), Some("hook_started" | "hook_progress" | "hook_response")) => {
            Label::SystemHook
        }
        (Some("system"), _) => Label::SystemOther,
        (Some("assistant"), _) => Label::Assistant,
        (Some("user"), _) => Label::User,
        (Some("stream_event"), _) => Label::StreamEvent,
        (Some("result"), _) => Label::Result,
        _ => Label::Other,
    }
}

/// Resumes `id` through the strict adapter and sends nothing. Returns whether the
/// expected ID arrived during the wait, which starts once the process is ready.
///
/// The adapter counts a resume as established once any frame except a control response
/// carries the expected `session_id`. Until then it refuses input.
fn claude_strict_resume(run: &Run, cwd: &Path, id: &str, extra: &[&str]) -> Check<bool> {
    let spec = run.spec(claude_launch(extra), cwd);
    let (session, events, _) = claude_open(run, spec, Some(id.into()))?;
    say("strict-initialize", Label::Ready);
    let by = run.by(QUIET)?;
    let mut frame = None;
    let arrived = loop {
        if let Some(event) = events.recv_until(Instant::now() + Duration::from_millis(20)) {
            let native = event.native.unwrap_or_default();
            if frame.is_none() && native["session_id"].is_string() {
                frame = Some(frame_kind(&native));
            }
        }
        let snapshot = session.snapshot();
        if snapshot.session_id.as_deref() == Some(id) && frame.is_some() {
            break Label::BeforeInput;
        }
        if snapshot.failure.is_some() {
            break Label::AdapterStopped;
        }
        if Instant::now() >= by {
            break Label::NotObserved;
        }
    };
    say("strict-id-without-input", arrived);
    if let Some(frame) = frame {
        say("strict-id-frame", frame);
    }
    Ok(arrived == Label::BeforeInput)
}

/// Repeats the wait over the raw transport, then sends one message. The adapter cannot
/// do this: it refuses input until the ID arrives.
fn claude_raw_resume(run: &Run, cwd: &Path, id: &str, extra: &[&str]) -> Check<()> {
    let mut launch = claude_launch(extra);
    launch.args.push(format!("--resume={id}"));
    let mut spec = run.spec(launch, cwd);
    spec.stdout_utf8 = RpcUtf8Mode::Strict;
    let (child, events) = RpcChild::spawn(spec).map_err(|_| Stop(Label::StartFailed))?;
    let send = |frame: Value| {
        child
            .send_line(&frame.to_string())
            .map_err(|_| Stop(Label::SessionFailed))
    };
    send(json!({
        "type": "control_request", "request_id": "evidence-1",
        "request": {"subtype": "initialize", "hooks": null},
    }))?;
    // The first ID reported: in which phase, by which frame, and whether it matches.
    let mut first: Option<(Label, Label, Label)> = None;
    let mut order = Vec::new();
    let mut note = |phase: Label, frame: &Value| {
        let kind = frame_kind(frame);
        if order.last() != Some(&kind) && order.len() < 24 {
            order.push(kind);
        }
        if kind != Label::ControlResponse && first.is_none() {
            if let Some(reported) = frame["session_id"].as_str() {
                let matched = if reported == id {
                    Label::Matched
                } else {
                    Label::Mismatched
                };
                first = Some((phase, kind, matched));
            }
        }
    };
    let by = run.by(REQUEST)?;
    loop {
        let frame = next_frame(&events, by)?.ok_or(Stop(Label::NoAnswer))?;
        note(Label::BeforeInput, &frame);
        if frame.pointer("/response/request_id") == Some(&json!("evidence-1")) {
            if frame.pointer("/response/subtype") != Some(&json!("success")) {
                return Err(Stop(Label::Rejected));
            }
            break;
        }
    }
    say("raw-initialize", Label::Ready);
    let by = run.by(QUIET)?;
    while let Some(frame) = next_frame(&events, by)? {
        note(Label::BeforeInput, &frame);
    }
    // Before sending, so that the message is sent only if its whole turn fits.
    let by = run.by(TURN)?;
    send(json!({
        "type": "user", "message": {"role": "user", "content": PROMPT},
        "parent_tool_use_id": null, "session_id": "",
    }))?;
    let turn = loop {
        let Some(frame) = next_frame(&events, by)? else {
            break Label::NoAnswer;
        };
        note(Label::AfterFirstInput, &frame);
        if frame_kind(&frame) == Label::Result {
            break if frame["subtype"] == "success" && frame["is_error"] == false {
                Label::Completed
            } else {
                Label::Failed
            };
        }
    };
    child.kill();
    say("raw-turn", turn);
    for kind in order {
        say("raw-frame-order", kind);
    }
    match first {
        Some((phase, kind, matched)) => {
            say("raw-session-id", phase);
            say("raw-id-frame", kind);
            say("raw-id-match", matched);
        }
        // Without a finished turn, a missing ID is not evidence of `not-reported`.
        None if turn == Label::Completed => say("raw-session-id", Label::NotReported),
        None => return Err(Stop(turn)),
    }
    Ok(())
}

/// A hook event can report the ID early, so the order with normal settings may come only
/// from the user's hooks. Safe mode turns hooks off, along with other customisations, so
/// its order applies only to safe mode.
pub(super) fn claude_resume_session_id_order() {
    // The first turn, then a strict and a raw resume with each kind of settings.
    let strict = REQUEST + QUIET + CLOSE;
    let raw = REQUEST + QUIET + TURN + CLOSE;
    let limit = REQUEST + TURN + CLOSE + 2 * (strict + raw);
    live(
        "claude_resume_session_id_order",
        Agent::Claude,
        limit,
        |run| {
            // Claude resumes a session only from its own folder, so each process uses this one.
            let folder = private_folder()?;
            let cwd = real(&folder)?;
            let id = {
                let (session, events, _) =
                    claude_open(run, run.spec(claude_launch(&[]), &cwd), None)?;
                claude_turn(run, &session, &events, |_| {})?;
                session
                    .snapshot()
                    .session_id
                    .ok_or(Stop(Label::NotReported))?
            };
            say("first-turn", Label::Completed);
            run.finish_process()?;
            for (settings, extra) in [
                (Label::NormalSettings, &[][..]),
                (Label::SafeMode, &["--safe-mode"]),
            ] {
                say("settings", settings);
                let arrived = claude_strict_resume(run, &cwd, &id, extra)?;
                run.finish_process()?;
                if !arrived {
                    claude_raw_resume(run, &cwd, &id, extra)?;
                    run.finish_process()?;
                }
            }
            Ok(())
        },
    );
}

pub(super) const AUTOCOMPACT: u64 = 100_000;

/// What text that mentions the option says about it. Only these bits are kept, never the
/// text.
pub(super) const REJECTED: u8 = 1;
pub(super) const IGNORED: u8 = 2;
pub(super) const UNCLEAR: u8 = 4;
/// A stderr line that the transport's log cut short. The rest could mention the option.
pub(super) const CUT: u8 = 8;

/// What stderr says about the option. Only [`StderrWords`] sets it.
pub(super) static STDERR_MENTIONS: AtomicU8 = AtomicU8::new(0);

/// Sees the transport's stderr log lines in memory and keeps only what they say about the
/// option.
pub(super) struct StderrWords;

impl log::Log for StderrWords {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        let line = record.args().to_string();
        let cut = line.ends_with(" chars)") && line.contains("… (+");
        let cut = if cut { CUT } else { 0 };
        STDERR_MENTIONS.fetch_or(mention(&line) | cut, Ordering::AcqRel);
    }
    fn flush(&self) {}
}

/// Lower-case letters and digits only, so `auto-compact` and `autoCompact` look the same.
fn squashed(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// What one line or sentence says about the option, or 0 if it doesn't mention it. It is
/// clear only if it names the exact option and plainly says that it is ignored or
/// rejected. A line about the feature or its settings, or one with a word such as "not"
/// before the answer or "if" anywhere, is unclear.
pub(super) fn mention(text: &str) -> u8 {
    if !squashed(text).contains("autocompact") {
        return 0;
    }
    let text = text.to_lowercase().replace('’', "'");
    let longer = |rest: &str| rest.starts_with(|c: char| c.is_alphanumeric() || c == '-');
    let exact = text
        .split("--autocompact")
        .skip(1)
        .any(|rest| !longer(rest));
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|word| !word.is_empty())
        .collect();
    let says = |stems: &[&str]| {
        words.iter().enumerate().any(|(i, word)| {
            let negative = |word: &&str| {
                ["not", "never", "no", "longer", "cannot"].contains(word) || word.ends_with("n't")
            };
            let before = &words[i.saturating_sub(2)..i];
            stems.iter().any(|stem| word.starts_with(stem)) && !before.iter().any(negative)
        })
    };
    let maybe = ["if", "unless", "when", "may", "might", "could"];
    let plain = exact && !words.iter().any(|word| maybe.contains(word));
    let rejected = says(&["reject", "invalid", "unknown", "unrecogni"]);
    match (rejected, says(&["ignor"])) {
        (true, false) if plain => REJECTED,
        (false, true) if plain => IGNORED,
        _ => UNCLEAR,
    }
}

/// Numbers Claude reports under an auto-compact window key, anywhere in `value`.
pub(super) fn reported_windows(value: &Value, out: &mut Vec<u64>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| reported_windows(item, out)),
        Value::Object(map) => {
            for (key, item) in map {
                let key = squashed(key);
                if key.contains("autocompact") && !key.contains("threshold") {
                    out.extend(item.as_u64());
                }
                reported_windows(item, out);
            }
        }
        _ => {}
    }
}

/// What the sentences in `value` say about the option. Names, such as a slash command's,
/// don't count.
pub(super) fn mentions(value: &Value) -> u8 {
    match value {
        Value::String(s) if s.contains(' ') => mention(s),
        Value::Array(items) => items.iter().fold(0, |all, item| all | mentions(item)),
        Value::Object(map) => map.values().fold(0, |all, item| all | mentions(item)),
        _ => 0,
    }
}

/// What a finished run shows. An unclear mention, a cut stderr line or two different
/// answers is inconclusive, whatever values Claude reports.
pub(super) fn autocompact_result(mentions: u8, windows: &[u64]) -> Label {
    match mentions {
        0 if windows.is_empty() => Label::AcceptedNotReported,
        0 if windows.iter().all(|window| *window == AUTOCOMPACT) => Label::ReportedSame,
        0 => Label::ReportedDifferent,
        REJECTED => Label::Rejected,
        IGNORED => Label::ReportedIgnored,
        _ => Label::Inconclusive,
    }
}

pub(super) fn claude_autocompact_option() {
    let limit = REQUEST + TURN + CATCH_UP;
    live("claude_autocompact_option", Agent::Claude, limit, |run| {
        if log::set_logger(&StderrWords).is_err() {
            return Err(Stop(Label::StartFailed));
        }
        log::set_max_level(log::LevelFilter::Warn);
        let folder = private_folder()?;
        let cwd = real(&folder)?;
        let tokens = AUTOCOMPACT.to_string();
        let mut spec = run.spec(claude_launch(&["--autocompact", &tokens]), &cwd);
        spec.env.set("CLAUDE_CODE_SKIP_PROMPT_HISTORY", "1");
        // Only `StderrWords` reads these lines. It keeps no text and prints nothing.
        spec.trace_stderr = true;
        let mut windows = Vec::new();
        let mut frames = 0;
        let opened = claude_open(run, spec, None);
        let turn = match &opened {
            Ok((session, events, response)) => {
                reported_windows(response, &mut windows);
                claude_turn(run, session, events, |frame| {
                    if matches!(
                        frame_kind(frame),
                        Label::SystemInit
                            | Label::SystemStatus
                            | Label::SystemOther
                            | Label::Result
                    ) {
                        reported_windows(frame, &mut windows);
                        frames |= mentions(frame);
                    }
                })
            }
            Err(stop) => Err(*stop),
        };
        // Let the stderr reader catch up before reading its answer.
        let by = run.by(CATCH_UP)?;
        std::thread::sleep(by.saturating_duration_since(Instant::now()));
        let stderr = STDERR_MENTIONS.load(Ordering::Acquire);
        let on_stderr = match stderr {
            0 => Label::No,
            CUT => Label::Unknown,
            _ => Label::Yes,
        };
        say("autocompact-on-stderr", on_stderr);
        let result = autocompact_result(stderr | frames, &windows);
        match turn {
            Ok(()) => say("turn", Label::Completed),
            // Claude can refuse to start with an option that it rejects.
            Err(_) if result == Label::Rejected => {}
            Err(stop) => {
                // Without a finished turn, only what Claude says shows anything.
                if stderr | frames != 0 {
                    say("autocompact", result);
                }
                return Err(stop);
            }
        }
        say("autocompact", result);
        Ok(())
    });
}

pub(super) fn claude_sign_in(output: &Output) -> (Label, Label) {
    let Ok(status) = serde_json::from_str::<Value>(&output.stdout) else {
        return (Label::Unknown, Label::Unknown);
    };
    let signed_in = match status["loggedIn"].as_bool() {
        Some(true) if output.success => Label::SignedIn,
        Some(false) => Label::NotSignedIn,
        _ => Label::Unknown,
    };
    let method = match status["authMethod"].as_str() {
        Some("none") => Label::AuthNone,
        Some("claude.ai") => Label::AuthClaudeAi,
        Some("api_key") => Label::AuthApiKey,
        Some("api_key_helper") => Label::AuthApiKeyHelper,
        Some("oauth_token") => Label::AuthOauthToken,
        Some("third_party") => Label::AuthThirdParty,
        _ => Label::Unknown,
    };
    (signed_in, method)
}

pub(super) fn claude_sign_in_status() {
    live("claude_sign_in_status", Agent::Claude, COMMAND, |run| {
        let folder = private_folder()?;
        let env = child_env(run.agent);
        let output = run.command(&real(&folder)?, &["auth", "status"], &env)?;
        let (signed_in, method) = claude_sign_in(&output);
        say("signed-in", signed_in);
        say("sign-in-type", method);
        // Built from the matched fixed values, never copied from the output.
        if signed_in == Label::SignedIn && method != Label::Unknown {
            let sample = json!({"loggedIn": true, "authMethod": method.text()});
            let sample = serde_json::to_string_pretty(&sample);
            let sample = sample.map_err(|_| Stop(Label::OutputUnreadable))?;
            save_sign_in_sample(&(sample + "\n"))?;
        }
        Ok(())
    });
}
