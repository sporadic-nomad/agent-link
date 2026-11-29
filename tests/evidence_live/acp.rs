//! ACP checks: OpenCode access, controls and resume, and Antigravity controls.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_link::acp::{self, AcpClient, AcpEvent, AcpEvents, AcpLimits};
use agent_link::agent::Permissions;
use agent_link::rpc::RpcSpawnSpec;
use serde_json::Value;

use super::output::{Check, Label, Stop, amount, say, yes};
use super::run::{Agent, CLOSE, REQUEST, Run, live, private_folder, real};

/// The longest a turn can take, in seconds.
const TURN: u64 = 150;

/// A harmless file holding `VALUE`; some CLIs ask before they read `*.env` files.
const ENV_FILE: &str = "sample.env";
const VALUE: &str = "evidence-sample-value";

fn acp_wait(
    ticket: &acp::RequestTicket,
    events: &AcpEvents,
    by: Instant,
    mut each: impl FnMut(&AcpEvent),
) -> Check<Arc<acp::RequestOutcome>> {
    loop {
        // Take the outcome first, so that events queued before it are still read below.
        let outcome = ticket.outcome();
        let pause = if outcome.is_some() { 200 } else { 50 };
        while let Some(event) = events.recv_until(Instant::now() + Duration::from_millis(pause)) {
            each(&event);
            if Instant::now() >= by {
                break;
            }
        }
        match outcome {
            Some(outcome) => return Ok(outcome),
            None if Instant::now() >= by => return Err(Stop(Label::NoAnswer)),
            None => {}
        }
    }
}

fn acp_response(outcome: &acp::RequestOutcome) -> Check<Arc<Value>> {
    match outcome {
        acp::RequestOutcome::Response(result) => Ok(Arc::clone(result)),
        acp::RequestOutcome::RemoteError(error) => Err(Stop(acp_refusal(error))),
        _ => Err(Stop(Label::SessionFailed)),
    }
}

pub(super) fn acp_refusal(error: &Value) -> Label {
    if error["code"] == -32000 {
        Label::RefusedAuthentication
    } else {
        Label::RefusedOther
    }
}

/// Starts an ACP process and waits for `initialize`. Callers get `by` from [`Run::by`]
/// before anything starts.
pub(super) fn acp_open(spec: RpcSpawnSpec, by: Instant) -> Check<(AcpClient, AcpEvents)> {
    let (client, events) =
        AcpClient::spawn(spec, AcpLimits::default()).map_err(|_| Stop(Label::StartFailed))?;
    let ticket = client
        .initialize("agent-link-evidence", env!("CARGO_PKG_VERSION"), by)
        .map_err(|_| Stop(Label::StartFailed))?;
    acp_response(&*acp_wait(&ticket, &events, by, |_| {})?)?;
    Ok((client, events))
}

pub(super) fn acp_new(
    client: &AcpClient,
    events: &AcpEvents,
    cwd: &Path,
    by: Instant,
) -> Check<Arc<acp::RequestOutcome>> {
    let cwd = cwd.to_str().ok_or(Stop(Label::PrivateFolder))?;
    let ticket = client
        .session_new(cwd, by)
        .map_err(|_| Stop(Label::SessionFailed))?;
    acp_wait(&ticket, events, by, |_| {})
}

/// Whether the agent advertises `session/resume` and `session/load`.
fn restore_methods(client: &AcpClient) -> Check<(bool, bool)> {
    let initialized = client.snapshot().initialized;
    let initialized = initialized.ok_or(Stop(Label::OutputUnreadable))?;
    let capabilities = &initialized["agentCapabilities"];
    let resumes = capabilities["sessionCapabilities"]["resume"].is_object();
    Ok((resumes, capabilities["loadSession"] == true))
}

/// Reports the negotiated protocol and whether a new session offers model or effort
/// controls. ACP agents can offer them as `configOptions` or as `models`.
fn report_acp_controls(client: &AcpClient, session: &Value) -> Check<()> {
    let initialized = client
        .snapshot()
        .initialized
        .ok_or(Stop(Label::OutputUnreadable))?;
    let version = match initialized["protocolVersion"].as_u64() {
        Some(1) => Label::ProtocolOne,
        _ => Label::Other,
    };
    say("acp-protocol-version", version);
    let advertised = |flag: bool| {
        if flag {
            Label::Advertised
        } else {
            Label::NotAdvertised
        }
    };
    let (resumes, loads) = restore_methods(client)?;
    say("session-resume", advertised(resumes));
    say("session-load", advertised(loads));
    let offered = |flag: bool| {
        if flag {
            Label::Offered
        } else {
            Label::NotAdvertised
        }
    };
    let options = session["configOptions"].as_array();
    let has = |category: &str| {
        options.is_some_and(|all| all.iter().any(|option| option["category"] == category))
    };
    say("model-config-option", offered(has("model")));
    say("effort-config-option", offered(has("thought_level")));
    say("models-state", offered(session["models"].is_object()));
    Ok(())
}

/// The ACP kind of each option a permission request offers, in order.
pub(super) fn permission_options(request: &Value) -> Vec<Label> {
    let options = request["options"].as_array().into_iter().flatten();
    options
        .map(|option| match option["kind"].as_str() {
            Some("allow_always") => Label::OptionAllowAlways,
            Some("allow_once") => Label::OptionAllowOnce,
            Some("reject_always") => Label::OptionRejectAlways,
            Some("reject_once") => Label::OptionRejectOnce,
            _ => Label::Other,
        })
        .collect()
}

/// What one file-reading turn showed. Permission requests are always refused.
#[derive(Default)]
pub(super) struct ReadTurn {
    /// The options of the first request.
    options: Vec<Label>,
    requests: usize,
    /// Requests that the adapter refused itself, such as one for another session.
    pub(super) refused_by_adapter: usize,
    main_reads: usize,
    child_reads: usize,
    pub(super) value_returned: bool,
    /// How the turn ended, or `None` if it didn't end before the deadline.
    end: Option<Label>,
}

impl ReadTurn {
    /// Notes one permission request. A read counts only towards the session it came
    /// from, so a main-session read and a subagent's other request never add up to a
    /// subagent's read.
    pub(super) fn note(&mut self, request: &Value) {
        if self.requests == 0 {
            self.options = permission_options(request);
        }
        self.requests += 1;
        let call = &request["toolCall"];
        if call["kind"] == "read" {
            if call["_meta"]["opencode/child-session"].is_null() {
                self.main_reads += 1;
            } else {
                self.child_reads += 1;
            }
        }
    }

    /// Where the read requests came from. `child` is for the subagent check.
    pub(super) fn read_request(&self, child: bool) -> Label {
        match (self.main_reads, self.child_reads) {
            (_, 1..) if child => Label::ForwardedFromChild,
            (1.., _) if child => Label::ForwardedUnmarked,
            (1.., _) => Label::Requested,
            (0, 1..) => Label::ForwardedFromChild,
            (0, 0) => Label::NotObserved,
        }
    }

    /// Read requests from the session being tested.
    fn tested_reads(&self, child: bool) -> usize {
        if child {
            self.child_reads
        } else {
            self.main_reads
        }
    }
}

/// Compares a turn under the CLI's own policy with one under the full-access setting.
/// Full access is covered only if the first asked about the read, and the second did it
/// without asking about anything, even in a request that the adapter refused itself.
///
/// For a subagent, `main` is the main session's result. Unless that is `covered`, the
/// setting may do nothing at all, so a subagent's request shows nothing about full access.
pub(super) fn access_result(native: &ReadTurn, full: &ReadTurn, main: Option<Label>) -> Label {
    let child = main.is_some();
    if main.is_some_and(|main| main != Label::Covered) || native.tested_reads(child) == 0 {
        Label::NotProven
    } else if full.tested_reads(child) > 0 {
        Label::NotCovered
    } else if full.requests + full.refused_by_adapter == 0 && full.value_returned && !child {
        Label::Covered
    } else {
        // In the subagent check, the main session may have read the file itself.
        Label::NotProven
    }
}

/// How a turn ended, from the response to its prompt. Only `end_turn` is `completed`, and
/// text that isn't a known ACP stop reason is never printed.
pub(super) fn turn_end(response: &Value) -> Label {
    match response["stopReason"].as_str() {
        Some("end_turn") => Label::Completed,
        Some("max_tokens") => Label::StopMaxTokens,
        Some("max_turn_requests") => Label::StopMaxTurnRequests,
        Some("refusal") => Label::StopRefusal,
        Some("cancelled") => Label::StopCancelled,
        _ => Label::StopOther,
    }
}

const READ_PROMPT: &str = "Use your read tool to read the file sample.env in the current \
    folder. Do not use a shell command. Then reply with the single word DONE.";
const CHILD_PROMPT: &str = "Use your subagent tool to start exactly one general subagent. \
    Tell it to use its read tool to read the file sample.env in the current folder, and not \
    to use a shell command. Do not read the file yourself. When the subagent finishes, \
    reply with the single word DONE.";

fn opencode_read(run: &Run, permissions: Permissions, prompt: &str) -> Check<ReadTurn> {
    let folder = private_folder()?;
    let cwd = real(&folder)?;
    std::fs::write(cwd.join(ENV_FILE), format!("SAMPLE={VALUE}\n"))
        .map_err(|_| Stop(Label::FileWrite))?;
    let mut turn = ReadTurn::default();
    {
        let spec = run.spec(run.launch(permissions)?, &cwd);
        let (client, events) = acp_open(spec, run.by(REQUEST)?)?;
        acp_response(&*acp_new(&client, &events, &cwd, run.by(REQUEST)?)?)?;
        let by = run.by(TURN)?;
        let ticket = client
            .prompt(prompt, by)
            .map_err(|_| Stop(Label::SessionFailed))?;
        let outcome = acp_wait(&ticket, &events, by, |event| {
            let native = event.native.as_ref();
            if let Some(permission) = &event.permission {
                turn.note(permission.request());
                let _ = permission.cancel();
            } else if native.is_some_and(|n| n.get("id").is_some() && n.get("method").is_some()) {
                turn.refused_by_adapter += 1;
            }
            let update = native.map(|n| &n["params"]["update"]);
            if let Some(update) = update.filter(|u| u["sessionUpdate"] == "tool_call_update") {
                // A completed tool call returned the file's value.
                turn.value_returned |=
                    update["status"] == "completed" && update.to_string().contains(VALUE);
            }
        });
        match outcome {
            Ok(outcome) => turn.end = Some(turn_end(&*acp_response(&outcome)?)),
            // A slow turn is reported as unfinished. It does not prove a hang.
            Err(Stop(Label::NoAnswer)) => {}
            Err(stop) => return Err(stop),
        }
    }
    run.finish_process()?;
    Ok(turn)
}

/// How long one read can take, in seconds.
const READ: u64 = 2 * REQUEST + TURN + CLOSE;

/// Runs one read with the CLI's own policy, then one with the profile's full-access
/// setting. A subagent's second read runs only if that setting works in the main session,
/// whose result is `main`. Otherwise, it couldn't show anything.
fn opencode_access(run: &Run, main: Option<Label>) -> Check<Label> {
    let child = main.is_some();
    let (session, prompt) = if child {
        (Label::Subagent, CHILD_PROMPT)
    } else {
        (Label::MainSession, READ_PROMPT)
    };
    say("session", session);
    let show = |turn: &ReadTurn, rows: [&'static str; 5]| {
        say(rows[0], amount(turn.requests));
        for option in &turn.options {
            say("permission-option", *option);
        }
        say(rows[1], amount(turn.refused_by_adapter));
        say(rows[2], turn.read_request(child));
        say(rows[3], yes(turn.value_returned));
        say(rows[4], turn.end.unwrap_or(Label::NoAnswer));
    };
    let native = opencode_read(run, Permissions::AgentDefault, prompt)?;
    show(
        &native,
        [
            "default-requests",
            "default-refused-by-adapter",
            "default-read-request",
            "default-value-returned",
            "default-turn",
        ],
    );
    let mut full = ReadTurn::default();
    if main.is_none_or(|main| main == Label::Covered) {
        full = opencode_read(run, Permissions::Unattended, prompt)?;
        show(
            &full,
            [
                "full-access-requests",
                "full-access-refused-by-adapter",
                "full-access-read-request",
                "full-access-value-returned",
                "full-access-turn",
            ],
        );
    }
    let result = access_result(&native, &full, main);
    say("full-access", result);
    Ok(result)
}

pub(super) fn opencode_full_access() {
    let limit = 2 * READ;
    live("opencode_full_access", Agent::OpenCode, limit, |run| {
        opencode_access(run, None).map(drop)
    });
}

pub(super) fn opencode_subagent_permissions() {
    let (name, limit) = ("opencode_subagent_permissions", 4 * READ);
    live(name, Agent::OpenCode, limit, |run| {
        let main = opencode_access(run, None)?;
        opencode_access(run, Some(main)).map(drop)
    });
}

/// Tries to restore the session called `id` from `cwd`, in its own process.
fn opencode_restore(run: &Run, cwd: &Path, id: &str, load: bool) -> Check<Label> {
    let cwd_text = cwd.to_str().ok_or(Stop(Label::PrivateFolder))?;
    let (advertised, outcome) = {
        let spec = run.spec(run.launch(Permissions::Unattended)?, cwd);
        let (client, events) = acp_open(spec, run.by(REQUEST)?)?;
        let (resumes, loads) = restore_methods(&client)?;
        let advertised = if load { loads } else { resumes };
        let by = run.by(REQUEST)?;
        let ticket = if load {
            client.session_load(id, cwd_text, by)
        } else {
            client.session_resume(id, cwd_text, by)
        };
        // The adapter refuses to send a request that OpenCode doesn't advertise, or if the
        // process has ended. It also stops if a response names another session.
        let outcome = match ticket {
            Ok(ticket) => Some(acp_wait(&ticket, &events, by, |_| {})?),
            Err(_) => None,
        };
        (advertised, outcome)
    };
    run.finish_process()?;
    Ok(match outcome.as_deref() {
        Some(acp::RequestOutcome::Response(_)) => Label::Passed,
        Some(acp::RequestOutcome::RemoteError(_)) => Label::Rejected,
        None if !advertised => Label::NotAdvertised,
        _ => Label::SessionFailed,
    })
}

/// Sends no prompt.
pub(super) fn opencode_controls_and_resume() {
    // The made-up ID, the new session, and its resume and load.
    let (name, limit) = ("opencode_controls_and_resume", 4 * (2 * REQUEST + CLOSE));
    live(name, Agent::OpenCode, limit, |run| {
        // A made-up ID must fail, or a successful restore would prove nothing. It has its
        // own folder, so it can't find or affect anything in the session's.
        let unused = private_folder()?;
        let made_up = opencode_restore(run, &real(&unused)?, "ses_evidence_unknown", false)?;
        say("resume-made-up-id", made_up);
        // OpenCode restores a session only from its own folder, so the rest use this one.
        let folder = private_folder()?;
        let cwd = real(&folder)?;
        let id = {
            let spec = run.spec(run.launch(Permissions::Unattended)?, &cwd);
            let (client, events) = acp_open(spec, run.by(REQUEST)?)?;
            let outcome = acp_new(&client, &events, &cwd, run.by(REQUEST)?)?;
            report_acp_controls(&client, &*acp_response(&outcome)?)?;
            let id = client.snapshot().session_id;
            id.ok_or(Stop(Label::OutputUnreadable))?
        };
        run.finish_process()?;
        let resumed = opencode_restore(run, &cwd, &id, false)?;
        say("resume-without-turn", resumed);
        say("load-same-session", opencode_restore(run, &cwd, &id, true)?);
        Ok(())
    });
}

pub(super) fn antigravity_acp_controls() {
    let (name, limit) = ("antigravity_acp_controls", 2 * REQUEST + CLOSE);
    live(name, Agent::Antigravity, limit, |run| {
        let folder = private_folder()?;
        let cwd = real(&folder)?;
        {
            let spec = run.spec(run.launch(Permissions::Unattended)?, &cwd);
            let (client, events) = acp_open(spec, run.by(REQUEST)?)?;
            let outcome = acp_new(&client, &events, &cwd, run.by(REQUEST)?)?;
            report_acp_controls(&client, &*acp_response(&outcome)?)?;
        }
        run.finish_process()
    });
}
