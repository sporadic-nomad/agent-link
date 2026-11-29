//! Codex checks: sign-in status, model lookup, and a thread's model and effort.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_link::agent::Permissions;
use agent_link::codex::{self, CodexAppServer, CodexEvents, CodexLimits};
use agent_link::portable::CompletionStatus;
use agent_link::rpc::{RpcChild, RpcUtf8Mode};
use serde_json::{Value, json};

use super::formats::{codex_pages_fit, report_format};
use super::output::{Check, Label, Stop, save_sign_in_sample, say};
use super::run::{
    Agent, CLOSE, COMMAND, PROMPT, REQUEST, Run, TOUCH, appears, child_env, live, next_frame,
    private_folder, real,
};

/// The longest each of these steps can take, in seconds: `initialize` and every page of
/// the model list, starting or resuming a thread, and a turn.
const LOOKUP: u64 = 60;
const THREAD: u64 = 60;
const TURN: u64 = 150;
/// How long a marker server gets to start, both during a lookup and with a thread.
const MARKER: u64 = 10;

/// The fixed text `codex login status` starts each result with, from the 0.172.0 source
/// (`codex-rs/cli/src/login.rs`). The rest of a line can hold part of an API key, so it is
/// never kept.
const CODEX_STATUS: &[(&str, Label, Label)] = &[
    (
        "Logged in using ChatGPT",
        Label::SignedIn,
        Label::AuthChatGpt,
    ),
    (
        "Logged in using access token",
        Label::SignedIn,
        Label::AuthAccessToken,
    ),
    (
        "Logged in using personal access token",
        Label::SignedIn,
        Label::AuthPersonalToken,
    ),
    (
        "Logged in using Amazon Bedrock API key",
        Label::SignedIn,
        Label::AuthBedrockKey,
    ),
    (
        "Logged in using Amazon Bedrock AWS access keys",
        Label::SignedIn,
        Label::AuthBedrockAws,
    ),
    (
        "Logged in using workload identity",
        Label::SignedIn,
        Label::AuthWorkload,
    ),
    ("API key configured - ", Label::SignedIn, Label::AuthApiKey),
    ("Not logged in", Label::NotSignedIn, Label::None),
];

/// A whole line must match, except after the API-key text, where a masked key follows.
pub(super) fn codex_sign_in(text: &str) -> Option<&'static (&'static str, Label, Label)> {
    text.lines().find_map(|line| {
        CODEX_STATUS
            .iter()
            .find(|(fixed, _, _)| line == *fixed || fixed.ends_with(' ') && line.starts_with(fixed))
    })
}

pub(super) fn codex_sign_in_status() {
    live("codex_sign_in_status", Agent::Codex, COMMAND, |run| {
        let folder = private_folder()?;
        let env = child_env(run.agent);
        let output = run.command(&real(&folder)?, &["login", "status"], &env)?;
        let stream = [("stdout", &output.stdout), ("stderr", &output.stderr)]
            .into_iter()
            .find_map(|(name, text)| Some((name, codex_sign_in(text)?)));
        let Some((name, (fixed, signed_in, method))) = stream else {
            say("signed-in", Label::Unknown);
            return Ok(());
        };
        println!("evidence status-stream: {name}");
        say("signed-in", *signed_in);
        say("sign-in-type", *method);
        save_sign_in_sample(&format!("{fixed}\n"))
    });
}

/// A text value as a TOML string for `-c`. Names with other characters are refused.
pub(super) fn toml_text(text: &str) -> Check<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-._:/".contains(c);
    if text.is_empty() || !text.chars().all(plain) {
        return Err(Stop(Label::OutputUnreadable));
    }
    Ok(format!("\"{text}\""))
}

/// `-c` options for a marker MCP server that only creates `path`.
fn codex_marker(path: &Path) -> Check<Vec<String>> {
    let path = path.to_str().ok_or(Stop(Label::PrivateFolder))?;
    Ok(vec![
        "-c".into(),
        format!("mcp_servers.evidence.command=\"{TOUCH}\""),
        "-c".into(),
        format!("mcp_servers.evidence.args=[{}]", toml_text(path)?),
    ])
}

/// Every page of `model/list`, without starting a thread. Calls `before_close` while the
/// process is still open.
fn codex_models(
    run: &Run,
    cwd: &Path,
    extra: &[String],
    page: u32,
    before_close: impl FnOnce() -> Check<()>,
) -> Check<Vec<Value>> {
    let mut launch = run.launch(Permissions::Unattended)?;
    launch.args.extend_from_slice(extra);
    let mut spec = run.spec(launch, cwd);
    spec.stdout_utf8 = RpcUtf8Mode::Strict;
    let (child, events) = RpcChild::spawn(spec).map_err(|_| Stop(Label::StartFailed))?;
    let by = run.by(LOOKUP)?;
    let send = |frame: Value| {
        child
            .send_line(&frame.to_string())
            .map_err(|_| Stop(Label::SessionFailed))
    };
    let answer = |id: u64| loop {
        let frame = next_frame(&events, by)?.ok_or(Stop(Label::NoAnswer))?;
        if frame["id"] == id && frame.get("method").is_none() {
            return frame
                .get("result")
                .filter(|result| result.is_object())
                .cloned()
                .ok_or(Stop(Label::Rejected));
        }
    };
    send(json!({"id": 1, "method": "initialize", "params": {
        "clientInfo": {"name": "agent-link-evidence", "version": env!("CARGO_PKG_VERSION")},
        "capabilities": {"experimentalApi": false},
    }}))?;
    answer(1)?;
    send(json!({"method": "initialized"}))?;
    let mut pages: Vec<Value> = Vec::new();
    let mut cursor = Value::Null;
    for id in 2..22 {
        send(json!({"id": id, "method": "model/list",
            "params": {"limit": page, "cursor": cursor}}))?;
        let result = answer(id)?;
        let next = result["nextCursor"].clone();
        pages.push(result);
        if next.is_null() {
            before_close()?;
            return Ok(pages);
        }
        if next == cursor {
            return Err(Stop(Label::OutputUnreadable));
        }
        cursor = next;
    }
    Err(Stop(Label::OutputTooLarge))
}

pub(super) fn codex_model_lookup() {
    let limit = LOOKUP + MARKER + CLOSE;
    live("codex_model_lookup", Agent::Codex, limit, |run| {
        let folder = private_folder()?;
        let cwd = real(&folder)?;
        let marker = cwd.join("mcp-started");
        let mut extra = codex_marker(&marker)?;
        for option in ["features.hooks=false", "history.persistence=\"none\""] {
            extra.extend(["-c".into(), option.into()]);
        }
        // A small page size, so that a longer list also shows how cursors work.
        let pages = codex_models(run, &cwd, &extra, 2, || {
            let by = run.by(MARKER)?;
            say("mcp-during-lookup", appears(&marker, by));
            Ok(())
        })?;
        run.finish_process()?;
        report_format(codex_pages_fit(&pages))
    });
}

#[derive(Clone)]
pub(super) struct Choice {
    pub(super) model: String,
    pub(super) effort: String,
}

/// The model and effort of a thread started without `-c` values. Kept only in memory.
pub(super) struct Baseline {
    pub(super) model: String,
    pub(super) effort: Option<String>,
}

/// Two choices whose models and efforts differ from the baseline, the catalogue's default
/// model and its effort, both chosen models' default efforts, and each other. A match can
/// then come only from that choice.
pub(super) fn codex_choices(pages: &[Value], baseline: &Baseline) -> Option<(Choice, Choice)> {
    let models = || pages.iter().filter_map(|p| p["data"].as_array()).flatten();
    let usual = |model: &Value| model["defaultReasoningEffort"].as_str().map(String::from);
    let catalogue_effort = models().find(|m| m["isDefault"] == true).and_then(usual);
    let mut choices: Vec<(Choice, Option<String>)> = Vec::new();
    for model in models().filter(|m| m["hidden"] == false && m["isDefault"] == false) {
        let Some(id) = model["model"].as_str().filter(|id| *id != baseline.model) else {
            continue;
        };
        let efforts = model["supportedReasoningEfforts"].as_array();
        for option in efforts.into_iter().flatten() {
            let Some(effort) = option["reasoningEffort"].as_str() else {
                continue;
            };
            let used = [&baseline.effort, &catalogue_effort, &usual(model)];
            if used.iter().all(|used| used.as_deref() != Some(effort)) {
                let choice = Choice {
                    model: id.into(),
                    effort: effort.into(),
                };
                choices.push((choice, usual(model)));
            }
        }
    }
    choices.iter().find_map(|(a, a_usual)| {
        let differs = |(b, b_usual): &&(Choice, Option<String>)| {
            b.model != a.model
                && b.effort != a.effort
                && a_usual.as_deref() != Some(&b.effort)
                && b_usual.as_deref() != Some(&a.effort)
        };
        Some((a.clone(), choices.iter().find(differs)?.0.clone()))
    })
}

/// Which known value Codex reported. [`codex_choices`] makes sure that they all differ.
/// With no effort configured, the baseline thread can report `null`.
pub(super) fn compare(
    reported: &Value,
    passed: &str,
    saved: Option<&str>,
    baseline: Option<&str>,
) -> Label {
    match reported.as_str() {
        Some(value) if value == passed => Label::Matched,
        Some(value) if Some(value) == saved => Label::KeptSaved,
        Some(value) if Some(value) == baseline => Label::Baseline,
        Some(_) => Label::Different,
        None if reported.is_null() && baseline.is_none() => Label::Baseline,
        None => Label::Missing,
    }
}

/// Without a choice, Codex gets no `-c` values and uses its own settings.
fn codex_open(
    run: &Run,
    cwd: &Path,
    choice: Option<&Choice>,
    extra: &[String],
) -> Check<(CodexAppServer, CodexEvents)> {
    let mut launch = run.launch(Permissions::Unattended)?;
    if let Some(choice) = choice {
        for (key, value) in [
            ("model", &choice.model),
            ("model_reasoning_effort", &choice.effort),
        ] {
            launch
                .args
                .extend(["-c".into(), format!("{key}={}", toml_text(value)?)]);
        }
    }
    launch.args.extend_from_slice(extra);
    let (app, events) = CodexAppServer::spawn(run.spec(launch, cwd), CodexLimits::default())
        .map_err(|_| Stop(Label::StartFailed))?;
    let by = run.by(REQUEST)?;
    let ticket = app
        .initialize("agent-link-evidence", env!("CARGO_PKG_VERSION"), by)
        .map_err(|_| Stop(Label::StartFailed))?;
    codex_wait(&ticket, &events, by)?.ok_or(Stop(Label::Rejected))?;
    Ok((app, events))
}

/// The response, or `None` for an error from Codex. Keeps reading events meanwhile.
fn codex_wait(
    ticket: &codex::RequestTicket,
    events: &CodexEvents,
    by: Instant,
) -> Check<Option<Arc<Value>>> {
    loop {
        match ticket.outcome().as_deref() {
            Some(codex::RequestOutcome::Response(result)) => return Ok(Some(Arc::clone(result))),
            Some(codex::RequestOutcome::RemoteError(_)) => return Ok(None),
            Some(_) => return Err(Stop(Label::SessionFailed)),
            None if Instant::now() >= by => return Err(Stop(Label::NoAnswer)),
            None => drop(events.recv_until(by.min(Instant::now() + Duration::from_millis(50)))),
        }
    }
}

fn codex_start(
    run: &Run,
    cwd: &Path,
    app: &CodexAppServer,
    events: &CodexEvents,
) -> Check<(String, Arc<Value>)> {
    let by = run.by(THREAD)?;
    let ticket = app
        .thread_start(json!({ "cwd": cwd }), by)
        .map_err(|_| Stop(Label::SessionFailed))?;
    let thread = codex_wait(&ticket, events, by)?.ok_or(Stop(Label::Rejected))?;
    let id = app
        .snapshot()
        .thread_id
        .ok_or(Stop(Label::OutputUnreadable))?;
    Ok((id, thread))
}

/// Sends the one short prompt and waits for its turn to complete.
fn codex_turn(run: &Run, app: &CodexAppServer, events: &CodexEvents) -> Check<()> {
    let by = run.by(TURN)?;
    let ticket = app
        .turn_start(PROMPT, by)
        .map_err(|_| Stop(Label::SessionFailed))?;
    codex_wait(&ticket, events, by)?.ok_or(Stop(Label::Rejected))?;
    let status = loop {
        if let Some(turn) = app.snapshot().last_turn {
            break turn.status;
        }
        if app.failure().is_some() {
            return Err(Stop(Label::SessionFailed));
        }
        if Instant::now() >= by {
            return Err(Stop(Label::NoAnswer));
        }
        drop(events.recv_until(by.min(Instant::now() + Duration::from_millis(50))));
    };
    if status != CompletionStatus::Completed {
        return Err(Stop(Label::SessionFailed));
    }
    say("turn", Label::Completed);
    Ok(())
}

/// The user's settings may already hold the values passed with `-c`, so a match proves
/// something only if they differ from a thread started without any. The settings
/// themselves are never read.
pub(super) fn codex_thread_model_and_effort() {
    // The model list, the baseline, two resumes, and two new threads, where the first also
    // waits for the marker and the second can have a turn.
    let started = REQUEST + THREAD + CLOSE;
    let limit = LOOKUP + CLOSE + 5 * started + MARKER + TURN;
    live(
        "codex_thread_model_and_effort",
        Agent::Codex,
        limit,
        |run| {
            let lookup = private_folder()?;
            let pages = codex_models(run, &real(&lookup)?, &[], 100, || Ok(()))?;
            run.finish_process()?;
            // Each process has its own new folder, even to resume a thread: Codex can do that
            // from any folder. A thread's own folder lasts until the check ends.
            let baseline_folder = private_folder()?;
            let cwd = real(&baseline_folder)?;
            let baseline = {
                let (app, events) = codex_open(run, &cwd, None, &[])?;
                let (_, thread) = codex_start(run, &cwd, &app, &events)?;
                Baseline {
                    model: thread["model"]
                        .as_str()
                        .ok_or(Stop(Label::OutputUnreadable))?
                        .into(),
                    effort: thread["reasoningEffort"].as_str().map(Into::into),
                }
            };
            run.finish_process()?;
            let Some((first, second)) = codex_choices(&pages, &baseline) else {
                say("thread-choices", Label::NotProven);
                return Ok(());
            };
            say("thread-choices", Label::Different);
            let report = |rows: [&'static str; 2],
                          thread: &Value,
                          passed: &Choice,
                          saved: Option<&Choice>| {
                let model = saved.map(|saved| saved.model.as_str());
                let effort = saved.map(|saved| saved.effort.as_str());
                let model = compare(
                    &thread["model"],
                    &passed.model,
                    model,
                    Some(&baseline.model),
                );
                let usual = baseline.effort.as_deref();
                let effort = compare(&thread["reasoningEffort"], &passed.effort, effort, usual);
                say(rows[0], model);
                say(rows[1], effort);
            };
            // Resumes `id`, which was started with `saved`, passing `passed` instead. False if
            // Codex refuses.
            let resume = |id: &str, saved: &Choice, passed: &Choice| {
                let folder = private_folder()?;
                let cwd = real(&folder)?;
                let resumed = {
                    let (app, events) = codex_open(run, &cwd, Some(passed), &[])?;
                    let by = run.by(THREAD)?;
                    let ticket = app
                        .thread_resume(id, json!({}), by)
                        .map_err(|_| Stop(Label::SessionFailed))?;
                    codex_wait(&ticket, &events, by)?
                };
                run.finish_process()?;
                let Some(thread) = resumed else {
                    return Ok(false);
                };
                let rows = ["resumed-thread-model", "resumed-thread-effort"];
                report(rows, &thread, passed, Some(saved));
                let same = thread["thread"]["id"] == id;
                let id = if same {
                    Label::Matched
                } else {
                    Label::Mismatched
                };
                say("resumed-thread-id", id);
                Ok(true)
            };

            let unused_folder = private_folder()?;
            let cwd = real(&unused_folder)?;
            let marker = cwd.join("mcp-started");
            let unused = {
                let extra = codex_marker(&marker)?;
                let (app, events) = codex_open(run, &cwd, Some(&second), &extra)?;
                let (id, thread) = codex_start(run, &cwd, &app, &events)?;
                let rows = ["new-thread-1-model", "new-thread-1-effort"];
                report(rows, &thread, &second, None);
                // Control for `codex_model_lookup`: a thread does start this marker server.
                let by = run.by(MARKER)?;
                say("mcp-with-thread", appears(&marker, by));
                id
            };
            run.finish_process()?;
            let without_turn = resume(&unused, &second, &first)?;
            // The second new thread needs a turn only if the first couldn't be resumed.
            let used_folder = private_folder()?;
            let cwd = real(&used_folder)?;
            let used = {
                let (app, events) = codex_open(run, &cwd, Some(&first), &[])?;
                let (id, thread) = codex_start(run, &cwd, &app, &events)?;
                let rows = ["new-thread-2-model", "new-thread-2-effort"];
                report(rows, &thread, &first, None);
                if !without_turn {
                    codex_turn(run, &app, &events)?;
                }
                id
            };
            run.finish_process()?;
            if without_turn {
                say("resume-without-turn", Label::Passed);
            } else if resume(&used, &first, &second)? {
                // The same resume works once a thread has had a turn.
                say("resume-without-turn", Label::NeedsTurn);
                say("resume-after-turn", Label::Passed);
            } else {
                say("resume-without-turn", Label::Rejected);
                say("resume-after-turn", Label::Rejected);
            }
            Ok(())
        },
    );
}
