# agent-link

Integrate external AI agent CLIs (Claude, Codex, Pi, OpenCode, Antigravity, and
work-in-progress Cursor) into Rust applications through PTY or structured stdio
transports.

- **Interactive PTY sessions (`Terminal`, `AgentTerminal`):** spawn a shell or agent,
  observe a headless `vt100` screen model, steer startup dialogs, and paste messages with
  screen-verified submission.
- **Headless stdio sessions (`Session`, native adapters, `RpcChild`):** drive Codex,
  Claude, Pi, and ACP agents (`opencode acp`, `agy acp`) through one `session` API —
  readiness, turn-end events, deduplicated reply text, and single-use approval tokens —
  or use the underlying protocol adapters and raw JSON-lines transport directly.
- **No UI or host-framework dependency:** applications own rendering and UX over a
  synchronous, thread-backed core, with optional Tokio adapters behind `tokio`.

**Version: 0.4.1** · **MSRV: 1.85** · **License: MIT.** Before 1.0, minor releases may
introduce breaking API changes. See the [user manual](docs/README.md) for usage guides
and [release preparation](CONTRIBUTING.md#release-preparation) for publication
requirements.

**Permission default: YOLO/unattended.** Built-in PTY and RPC profile launches allow
tools without approval where supported (and disable Codex's sandbox). Set
`Permissions::AgentDefault` or `Permissions::Custom` to restrict launches; folder trust
(`TrustPolicy`) defaults to off. See
[permission configuration](docs/permissions-and-probes.md#permission-defaults-permissions).

## Contents

| Module | Feature | Purpose |
| --- | --- | --- |
| `pty` (`Terminal`), `env`, `shell`, `identity`, `resolve`, `proc` | always | PTY sessions (openpty / ConPTY) with bounded event channels, foreground checks, replay recovery, environment/shell helpers, and process-group teardown. [Guide](docs/pty-and-screen.md). |
| `screen` (`Vt100Model`) | `screen` (default) | Headless terminal parser fed before receivers: screen rows, cursor, modes, title/progress/sync-frame signals, and optional query replies. [Guide](docs/pty-and-screen.md#headless-screen-model-screen-feature). |
| `agent` (`AgentTerminal`) | `agent` (default) | Built-in CLI profiles, launch lines, startup dialog steering, readiness/activity events, verified one-at-a-time delivery, and conversation reset. [Guide](docs/agents-and-delivery.md). |
| `agent::turns` | `turns` | Controlled final-reply / completion observation on isolated macOS arm64 PTYs ([Claude](docs/agents-and-delivery.md#claude-pty-final-replies) · [Codex, Pi, Cursor](docs/pty-transcript-sources.md)), plus best-effort `ambient` transcript and OpenCode TUI-server feeds on Unix and Windows ([Ambient turns](docs/pty-ambient-turns.md)). |
| `agent::questions` | `questions` | Interactive question observation and bounded answer tickets from verified transcripts, Cursor approvals, OpenCode feeds, or screen-corroborated ambient sources. [Guide](docs/agents-and-delivery.md#pty-questions). |
| `tools` (`AgentTools`) | `tools` | Per-run consumer-owned CLI command and MCP server attachments with temporary configuration cleanup. [Guide](docs/application-tools.md). |
| `program` (`find_program`), `final_env` (`FinalEnv`) | `agent` | Login-shell executable + `PATH` discovery and post-rc environment pinning for RPC launches. [Guide](docs/permissions-and-probes.md#finding-a-program-program). |
| `probe` (`probe_agents*`, `probe_profile_detailed`, `probe_models`) | `probe`, `probe-models` | CLI installation, version, and three-way sign-in checks; prompt-free model discovery (`probe-models`). Fixed results support `serde`. [Guide](docs/permissions-and-probes.md#cli-installation--sign-in-probes-probe-feature). |
| `session` (`Session`) | `session` | Unified headless session API over `codex`, `claude`, `acp` (`opencode`, `antigravity`), and `pi`: handshake readiness, single-turn sends, reply reconciliation, single-use approvals, and Pi extension dialogs whose expiry cancellations can queue even while the control queue is full. [Guide](docs/sessions.md). |
| `rpc` (`RpcChild`) | `rpc` | Bounded JSON-lines stdio transport with tracked writes, stderr tail, and process-group teardown. [Guide](docs/rpc-and-native-adapters.md#generic-json-lines-rpc-rpc). |
| `codex`, `acp`, `claude`, `pi` | `codex`, `acp`, `claude`, `pi` | Owned-stdio native protocol adapters beneath `session` (`CodexAppServer`, `AcpClient`, `ClaudeSession`, `PiSession`). [Guide](docs/rpc-and-native-adapters.md). |
| `portable` (`EventV1`), `approvals` (`Executor`) | native adapters / `approvals` | Versioned cross-adapter event projection (`EventV1`) and bounded worker pool for native approval callbacks. [Guide](docs/rpc-and-native-adapters.md#portable-event-projection-portable). |
| `observers` (`ObserverHub`), `transcript` (`Projector`) | `observers`, `transcript` | Multi-viewer raw PTY fanout with slow-viewer disconnects, and bounded presentation projection with explicit gaps. [Guide](docs/async-and-presentation.md). |
| `async_api` (`EventStream`) | `tokio` | Async event streams, awaitable delivery/session/turn receivers, `send_async`, and `kill_async` (`tokio` `sync` + `rt` only). [Guide](docs/async-and-presentation.md#async-integration-tokio-feature). |

**Workspace companion crates:** [`agent-link-config`](docs/workspace-crates.md#agent-link-config-config) manages host agent settings, roles, versioned secrets, launch materialization, and status/model caching. Three unpublished crates — [`agent-link-supervisor`](docs/workspace-crates.md#agent-link-supervisor-supervisor), [`agent-link-daemon`](docs/workspace-crates.md#agent-link-daemon-daemon), and [`agent-link-http`](docs/workspace-crates.md#agent-link-http-http) — provide durable SQLite worker supervision, Unix loopback IPC, and read-only HTTP/SSE presentation without adding dependencies to `agent-link`.

```toml
[dependencies]
agent-link = "0.4" # default: screen + agent
# agent-link = { version = "0.4", default-features = false }
# agent-link = { version = "0.4", features = ["session", "tokio"] }
# agent-link = { version = "0.4", features = ["rpc", "probe", "tools", "tokio"] }
```

## Examples

Runnable programs live in [`examples/`](examples/) (`tests/readme.rs` verifies the excerpts below against compiled code):

- **Quoted below:** [`bare_shell`](examples/bare_shell.rs), [`agent_send`](examples/agent_send.rs), [`session_prompt`](examples/session_prompt.rs) (`--features session`), [`rpc_child`](examples/rpc_child.rs) (`--features rpc`).
- **Additional offline examples:** [`custom_profile`](examples/custom_profile.rs), [`application_tools`](examples/application_tools.rs) (`--features tools`), [`probe_agents`](examples/probe_agents.rs) (`--features probe`), [`tokio_shell`](examples/tokio_shell.rs) (`--no-default-features --features tokio`), [`pty_recovery_observers`](examples/pty_recovery_observers.rs) (`--features "screen,observers,transcript"`), [`capture`](examples/capture.rs) (`--features screen`).
- **Direct adapter examples:** [`codex_app_server`](examples/codex_app_server.rs) (`--features codex`), [`acp_prompt`](examples/acp_prompt.rs) (`--features acp`), [`claude_session`](examples/claude_session.rs) (`--features claude`).

### Bare PTY shell

```sh
cargo run -p agent-link --example bare_shell
```

Spawns your login shell, writes a command, reads raw output events until `hello` arrives, then inspects `term.screen()` and kills the session ([`examples/bare_shell.rs`](examples/bare_shell.rs)):

```rust
let cwd = std::env::current_dir()?;
let size = PtySize { rows: 24, cols: 80 };
let (term, events) = Terminal::spawn(SpawnSpec::shell(cwd, size))?;
let pid = term.pid().unwrap_or_default();
println!("session {}: pid {pid}", term.id());
// The quote (cmd.exe: the caret) splits the word, so the shell's echo of the typed line
// never reads `hello`, only the command's output does. cmd.exe ends a line with `\r`.
let line: &[u8] = if cfg!(windows) {
    b"echo hel^lo\r"
} else {
    b"echo hel''lo\n"
};
term.write(line)?; // queued; the session's writer thread types it

// Print the output until the command's own output arrived…
let deadline = Instant::now() + OUTPUT_WAIT;
let mut seen = String::new();
while !seen.contains("hello") {
    match events.recv_deadline(deadline) {
        Ok(Event::Output { bytes, .. }) => {
            let text = String::from_utf8_lossy(&bytes);
            println!("output: {text:?}");
            seen.push_str(&text);
        }
        Ok(Event::Exit { .. }) => return Err("the shell exited first".into()),
        Ok(_) => {} // title and frame events from the screen model
        Err(_) => return Err(format!("no `hello` within {OUTPUT_WAIT:?}").into()),
    }
}
```

### Interactive agent delivery over PTY

```sh
cargo run -p agent-link --example agent_send -- claude "Reply with the single word: pong"
```

Runs a real turn on an installed, signed-in CLI (`claude`, `opencode`, `pi`, `codex`, or `cursor`) with default YOLO permissions and explicit folder trust ([`examples/agent_send.rs`](examples/agent_send.rs)):

```rust
let mut agent = AgentSpec::new(profile);
// YOLO/unattended permissions are the default. Explicitly trust this working folder
// so startup can complete without an interactive renderer.
agent.trust = TrustPolicy::unattended();
let cwd = std::env::current_dir()?;
let (term, events) = AgentTerminal::spawn(SpawnSpec::shell(cwd, SIZE), agent)?;

term.launch()?; // types the profile's launch line into the shell
let deadline = Instant::now() + READY_WAIT;
loop {
    let state = match events.recv_deadline(deadline) {
        Ok(Event::AgentState { state, .. }) => state,
        Ok(_) => continue, // output, titles, activity
        Err(_) => return Err(failure(&term, &format!("not ready within {READY_WAIT:?}"))),
    };
    println!("state: {state:?}");
    match state {
        AgentState::Ready => break,
        AgentState::Exited => return Err(failure(&term, "the session ended")),
        _ => {} // starting, a startup dialog being answered
    }
}
drop(events); // not read from here on: an undrained receiver would stall the session

let opts = SendOptions {
    submit: true, // paste, then an Enter verified on screen
    ..SendOptions::default()
};
let ticket = term.send(message, opts);
let Some(outcome) = ticket.wait(DELIVERY_WAIT) else {
    let what = format!("no outcome within {DELIVERY_WAIT:?}");
    return Err(failure(&term, &what));
};
```

`Delivered` requires observed paste text followed by fresh screen evidence from a readable composer. Otherwise the ticket reports `PastedUnsubmitted`, `Aborted(reason)` (such as `ForegroundUnproven`, `DialogBlocking`, or `SubmitUnverified`), or `UnverifiedEnter` when explicitly opted into `UnreadableComposer::EnterOnce`. See [Agents & Delivery](docs/agents-and-delivery.md).

### Unified native session API

```sh
cargo run -p agent-link --example session_prompt --features session -- claude
```

Runs a real headless turn on `codex` (default), `claude`, `opencode`, `antigravity`, or `pi` through one code path selected by `AgentProfile::rpc_protocol` (`cursor` has no native adapter and returns `SessionError::Unsupported` before spawn). From [`examples/session_prompt.rs`](examples/session_prompt.rs):

```rust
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
```

The example checks the 120-second deadline before handling each queued event.

```rust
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
```

An ACP interrupt is written ahead of the next prompt. Claude matches named results against the outstanding message’s UUID across the whole list.

The session facade is validated offline against the fake-agent peer on macOS rather than live CLIs; see [Unified Sessions](docs/sessions.md) for resume, deadlines, `tokio` async waits, and protocol-specific limits.

### Raw JSON-lines stdio child

```sh
cargo run -p agent-link --example rpc_child --features rpc
```

Uses `cat` as a stand-in JSON-lines process over `RpcChild` ([`examples/rpc_child.rs`](examples/rpc_child.rs)):

```rust
// A raw command; built-in profile RPC launches add YOLO/unattended settings by default.
let launch = RpcLaunch::new("cat", &[]);
let mut spec = RpcSpawnSpec::new(launch, std::env::current_dir()?);
spec.log_tag = "example".into(); // log lines read `[example:cat] …` (`log` facade)
spec.log_key = "cat".into();
// Validate the spec before replacing an existing child. Only Windows checks launcher
// PATH resolution here; Unix resolves it in the spawned login shell.
// Success does not guarantee that spawning or agent startup will succeed.
preflight(&spec)?;
let (child, events) = RpcChild::spawn(spec)?;
println!("child {}: pid {}", child.id(), child.pid());

// One call per event, on a thread of the crate's: print it, report the echo or an exit.
let (done_tx, done_rx) = mpsc::channel();
forward_rpc(events, move |event| match event {
    RpcEvent::Line { seq, line, .. } => {
        println!("line {seq}: {line}");
        if line == REQUEST {
            let _ = done_tx.send(Ok(()));
        }
    }
    RpcEvent::Error { error, .. } => {
        let _ = done_tx.send(Err(format!("RPC transport failed: {error}")));
    }
    RpcEvent::Exit { stderr_tail, .. } => {
        let _ = done_tx.send(Err(format!("the child exited; stderr: {stderr_tail}")));
    }
    _ => {}
})?;

child.send_line(REQUEST)?; // the writer thread appends `\n` and flushes
```

## Core Contracts

Full behavioral specifications live in the [user manual](docs/README.md); host integrations rely on six core rules:

- **Bounded channels and input budgets.** PTY receivers buffer 1,024 events and RPC receivers default to 8 (`RpcLimits`). Drain or drop every receiver so backpressure does not stall child reads. `InputLimits`, `AgentLimits`, and `RpcLimits` bound active and queued writes without blocking on the child.
- **Synchronous calls, bounded teardown.** Host calls enqueue work without waiting on child I/O. Dropping or killing a handle terminates its process group (Unix) or Job Object / process tree (Windows), waits ~2 s to reap the direct child, and resolves pending tickets immediately. Use `kill_async()` in async runtimes.
- **Tickets are authoritative; shutdown events are best effort.** Always inspect `Ticket`, `RequestTicket`, `ReplyTicket`, or `RpcWriteReceipt` outcomes. Do not automatically resend unverified or failed turns.
- **Conservative PTY delivery.** Unknown foreground ownership is refused (`ExactOnly` by default). `Delivered` confirms screen-observed composer submission, not provider execution; unreadable composers never receive Enter unless `UnreadableComposer::EnterOnce` is explicitly set (`UnverifiedEnter`). [Details](docs/agents-and-delivery.md).
- **Strict native sessions and single-use approvals.** `Session::send` never queues (`NotReady` / `Busy`), resume never falls back to a fresh session ID, and unanswered approvals expire and close the session (5 minutes by default). [Details](docs/sessions.md) · [Native adapters](docs/rpc-and-native-adapters.md).
- **Privacy and child identity.** RPC payloads, arguments, and stderr are omitted from logs unless `trace` / `trace_stderr` is enabled; `AGENT_LINK_TRACE` controls agent controller diagnostics. Children see `TERM=xterm-256color`, `COLORTERM=truecolor`, and scrubbed host-terminal variables unless overridden by `EnvPolicy`.

## Agent CLIs

| Profile | Recorded screen evidence | Managed PTY startup | Headless `Session` / RPC |
| --- | --- | --- | --- |
| `claude` | 2.1.293, 2.1.296 (live smoke 2.1.295) | Folder-trust & bypass-permissions dialogs; readable composer | `ClaudeStreamJson` (`claude`) |
| `codex` | 0.154.0 (wording since 0.142.5) | Pre-trust flag; trust, full-access & update prompts; readable composer | `CodexAppServer` (`codex app-server`) |
| `pi` | 0.85.1 | Pre-trust flag & project-trust dialog; readable composer | `PiRpc` (`pi --mode rpc`) |
| `opencode` | 1.18.21 | No startup dialog; composer unreadable (`SubmitUnverified` unless `EnterOnce`) | `Acp` (`opencode acp`) |
| `cursor` (**WIP**) | 2026.09.23, 2026.11.13 | Pre-trust flag & workspace-trust dialog; authenticated startup/composer unverified | Unsupported |
| `antigravity` | 1.5.17 ([validation](docs/antigravity-validation.md)) | Unsupported (use raw `Terminal` for interactive TUI) | `Acp` (`agy acp`) |

Screen detection tracks recorded CLI output and can break if a CLI release rewords prompts; override profiles with `ProfileRegistry::register` or inspect per-operation metadata via `AgentProfile::compatibility()`. See [permission validation](docs/permission-validation.md), [launch validation](docs/agent-launch-validation.md), and [Permissions & Probes](docs/permissions-and-probes.md).

## Platforms

- **macOS (verified):** developed and tested natively against real shells. Concurrent `openpty` calls in one process can occasionally fail (`Unknown error: -6`); serialize concurrent `Terminal::spawn` calls or retry.
- **Linux (unverified):** shares the Unix implementation; native CI is configured, but runtime support is unverified for this release.
- **Windows (unverified):** ConPTY and Job Objects with heuristic foreground answers; native CI is configured, but runtime support is unverified. Because ConPTY can hold output pipes open after child exit, poll `Terminal::try_wait` while draining events and explicitly drop or kill finished sessions.

Cross-compilation establishes compilation only, not runtime support.

## Documentation & Development

- **User manual:** [docs/README.md](docs/README.md) — [Getting Started](docs/getting-started.md), [PTY & Screen](docs/pty-and-screen.md), [Agents & Delivery](docs/agents-and-delivery.md), [Permissions & Probes](docs/permissions-and-probes.md), [Unified Sessions](docs/sessions.md), [RPC & Native Adapters](docs/rpc-and-native-adapters.md), [Async & Presentation](docs/async-and-presentation.md), [Workspace Crates](docs/workspace-crates.md), [Recipes & Troubleshooting](docs/recipes-and-troubleshooting.md), [Adding an Agent](docs/adding-an-agent.md).
- **API docs:** `cargo doc -p agent-link --all-features --open`
- **Contributing & releases:** [CONTRIBUTING.md](CONTRIBUTING.md) · **Changelog:** [CHANGELOG.md](CHANGELOG.md)
- **Validation:** run `python3 scripts/check.py --skip-tests` for doc-link, formatting, feature-matrix Clippy, and rustdoc checks across all workspace crates (requires a C compiler for `agent-link-supervisor`'s bundled SQLite), or `python3 scripts/check.py` for the full non-live suite. Live CLI tests are `#[ignore]`d.

## License

Licensed under the [MIT License](LICENSE).
