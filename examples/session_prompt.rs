//! Real model turn through the unified session facade (`session` feature): one code path
//! for every built-in profile with a native protocol. Run it explicitly against an
//! installed and signed-in CLI: `codex` (default), `claude`, `opencode`, `antigravity` or
//! `pi`.
//!
//! ```text
//! cargo run -p agent-link --example session_prompt --features session
//! cargo run -p agent-link --example session_prompt --features session -- claude
//! ```
//!
//! The agent starts in the current directory with the profile's default unattended
//! (YOLO) permissions. Any approval request that still arrives is denied, and any question
//! from a Pi extension is cancelled.

use std::error::Error;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use agent_link::agent::ProfileRegistry;
use agent_link::portable::CompletionStatus;
use agent_link::session::{Session, SessionEvents, SessionSpec};

const PROMPT: &str = "Reply with one short greeting.";
/// Longer than the spec's startup timeout (60 seconds by default), which settles
/// readiness first.
const READY_WAIT: Duration = Duration::from_secs(90);
/// The agent's acknowledgement of the turn, which is all that `send`'s deadline bounds.
const SEND_WAIT: Duration = Duration::from_secs(30);
/// One turn, from `send` to the event that ends it.
const TURN_WAIT: Duration = Duration::from_secs(120);

fn main() -> Result<(), Box<dyn Error>> {
    let id = std::env::args().nth(1).unwrap_or_else(|| "codex".into());
    let profile = ProfileRegistry::builtin()
        .get(&id)
        .ok_or("usage: session_prompt [codex|claude|opencode|antigravity|pi]")?;
    // The profile declares its protocol. `cursor` declares none, so `Session::spawn`
    // refuses it before starting anything.
    let spec = SessionSpec::from_profile(profile, std::env::current_dir()?);
    let session_id = run(spec, PROMPT, &mut io::stdout().lock())?;
    match session_id {
        Some(id) => println!("Session {id}: pass it to `SessionSpec::with_resume` to continue"),
        None => println!("The agent reported no session ID"),
    }
    Ok(())
}

/// Starts the session, runs one turn and returns the native session ID. Dropping the
/// session on return closes it and tears the child down.
pub(crate) fn run(
    spec: SessionSpec,
    prompt: &str,
    output: &mut impl Write,
) -> Result<Option<String>, Box<dyn Error>> {
    let (session, mut events) = Session::spawn(spec)?;
    let info = match session.ready().wait_until(Instant::now() + READY_WAIT) {
        Some(outcome) => outcome?, // why the handshake failed, if it did
        None => return Err("the handshake did not finish in time".into()),
    };
    writeln!(output, "Ready: {:?}", info.protocol)?;
    // The same short deadline on every protocol: it bounds the agent's acknowledgement,
    // never the turn. A Pi dialog can hold that up, but this loop cancels each one at
    // once; a host whose user answers them needs longer. Missing it ends the session,
    // and nothing is resent.
    let end = Instant::now() + TURN_WAIT;
    session.send(prompt, Instant::now() + SEND_WAIT)?;
    print_turn(&session, &mut events, end, output)?;
    Ok(session.session_id())
}

/// Prints each event that arrives within the turn's time budget.
pub(crate) fn print_turn(
    session: &Session,
    events: &mut SessionEvents,
    end: Instant,
    output: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    let mut last_item = None;
    while let Some(event) = events.recv_until(end) {
        // A queued event can be returned after the deadline.
        if Instant::now() >= end {
            break;
        }
        if let Some(approval) = &event.approval {
            // Deny this one request: an unanswered one would expire and end the session.
            // Under an automatic `ApprovalPolicy`, the token is already used: read
            // `event.auto_answer` instead.
            let _reply = approval.deny()?;
            writeln!(output, "\n[denied an approval request]")?;
        }
        if let Some(dialog) = &event.dialog {
            // A question from a Pi extension, never an approval. Cancelling gives the
            // extension its default; an unanswered one is cancelled at its deadline.
            let _reply = dialog.cancel()?;
            writeln!(output, "\n[cancelled an extension dialog]")?;
        }
        // Each reply item's text once, as it streams, on every protocol. Other threads
        // (such as Codex subagents) and replayed history have none.
        if let Some(reply) = event.reply() {
            // A new item, or one that the agent rewrote, starts on a new line.
            if reply.rewrite || last_item.is_some_and(|item| item != reply.item) {
                writeln!(output)?;
            }
            last_item = Some(reply.item);
            write!(output, "{}", reply.text)?;
            output.flush()?;
        }
        if let Some(turn) = event.turn_end {
            // Only a native success counts: not a refused, interrupted, failed or
            // unknown turn.
            if turn.rejected || turn.status != CompletionStatus::Completed {
                let error = format!("turn did not succeed: {turn:?}; do not automatically resend");
                return Err(error.into());
            }
            writeln!(output, "\nTurn completed")?;
            return Ok(());
        }
    }
    // A timeout or the end of the stream: the session's failure tells them apart.
    match session.failure() {
        Some(failure) => {
            let error = format!(
                "session ended before the turn did: {failure}; do not automatically resend"
            );
            Err(error.into())
        }
        None => Err("the turn timed out; do not automatically resend".into()),
    }
}
