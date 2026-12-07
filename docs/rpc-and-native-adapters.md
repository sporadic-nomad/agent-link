# Headless Stdio (`rpc`) & Native Protocol Adapters

This chapter covers the layer beneath the [unified session facade](sessions.md): the generic line transport (`rpc`), versioned portable events (`portable`), the bounded native adapters (`codex`, `acp`, `claude` and `pi`), and opt-in approval callbacks (`approvals`).

**To drive Codex, Claude, Pi or an ACP agent, start with [Unified Sessions](sessions.md).**
Its `session::Session` gives every profile with a native protocol one code path: the
handshake, readiness, turn ends, approvals, Pi's dialogs and resume. It runs on the
adapters described here, whose semantics, limits and evidence it keeps. Use an adapter
directly for what the facade doesn't cover, or reach it from a running session with
`Session::native`. Use `rpc` for a CLI without a native adapter.

To attach your application's own CLI commands or MCP servers without global installation
or configuration, enable the optional [application tools facade](application-tools.md).
It prepares the `RpcLaunch` passed to these transports; the application still implements
its tools and server lifecycle.

**Prev:** [Unified Sessions](sessions.md) · **Next:** [Async & Presentation](async-and-presentation.md)

---

## Generic JSON-Lines RPC (`rpc`)

Enable `rpc` (implies `agent`) to run any headless CLI over line-delimited stdio without a PTY.

### Spawning and `preflight`

```rust
use agent_link::agent::{ProfileRegistry, RpcLaunchOptions};
use agent_link::rpc::{preflight, RpcChild, RpcEvent, RpcSpawnSpec, RpcUtf8Mode};

let launch = ProfileRegistry::builtin()
    .get("pi")
    .unwrap()
    .rpc_launch_with_options(&RpcLaunchOptions::default())?;

let mut spec = RpcSpawnSpec::new(launch, std::env::current_dir()?);
spec.stdout_utf8 = RpcUtf8Mode::Strict; // Reject invalid stdout UTF-8

preflight(&spec)?; // Validates limits, cwd, and platform-specific command construction
let (child, events) = RpcChild::spawn(spec)?;
```

On Unix, `preflight` checks shell arguments and quoting; the spawned login shell
resolves the agent executable. On Windows, `preflight` also resolves the launcher
on the child's effective PATH, with the child's `PATHEXT` (Windows' default if it gets
none), before spawning.
Preflight does not reserve resources or guarantee spawn or agent startup. In particular,
an absent Unix launcher can pass both preflight and spawn, then emit `RpcEvent::Exit`.
Inspect its stderr tail and use `RpcChild::try_wait` to observe the shell's exit status.

### Choosing the program, model and extra arguments

`RpcLaunch::for_profile` checks these options before it calls the profile, so an
unsupported one never starts a process:

```rust
use agent_link::agent::{ModelChoice, RpcLaunch};

let options = RpcLaunchOptions::default()
    .with_launcher_override("/opt/codex/bin/codex")
    .with_model(ModelChoice::new("gpt-5.1").with_effort("high"))
    .with_extra_args(["-c", r#"history.persistence="none""#]);
let profile = ProfileRegistry::builtin().get("codex").unwrap();
let launch = RpcLaunch::for_profile(profile.as_ref(), &options)?;
```

**Use it instead of `profile.rpc_launch_with_options(...)` when any of these is set.**
Built-ins check their options either way, but a host profile written before these options
existed would ignore them. `AgentTools::rpc_launch` uses the same check.

| Profile | Program | Model | Effort | Extra arguments |
| --- | --- | --- | --- | --- |
| Claude | Yes | `--model <id>` | `--effort <level>` | Yes |
| Codex | Yes | `-c model="<id>"` | `-c model_reasoning_effort="<level>"` | Yes |
| Pi | Yes | `--model <id>` | `--thinking <level>` | Yes |
| OpenCode, Antigravity | Yes | No; see [ACP sessions](#acp-models-and-modes) | No; see [ACP sessions](#acp-models-and-modes) | Yes |
| Cursor | No RPC launch | No | No | No |

- **Order:** the profile's own arguments (including permissions and any session flag), the
  model, the effort, the extra arguments, then the tool options that
  `AgentTools::rpc_launch` adds. If the launch's own arguments contain `--`, all of these
  options go before it. A `--` that is the value of a listed Claude, Pi or Antigravity option
  doesn't count. A host profile can override `options_end` to do the same. Without a model
  or extra arguments, the session flag stays after custom permission arguments, as before.
  `AgentTools::configure_rpc` has no profile, so it still refuses a launch with `--` if it
  has to add options, and so does `AgentTools::rpc_launch` if that `--` is an option's value.
  `AgentTools::rpc_launch` also refuses a launch with `--` if it has to add options,
  `resume` or `probe` is set, and there is no model or extra argument. Otherwise, the
  session flag would be left after `--` and ignored.
- **Program:** one executable name or an absolute path, without arguments. Relative paths
  are refused, because they could run a program from the working folder.
- **Model:** an effort needs a model. The levels are the same as for
  [terminals](agents-and-delivery.md#pty-model-and-reasoning-effort). Codex gets TOML
  strings, so a model named `5.1` stays text. **These apply only to new Codex threads. A
  resumed thread keeps its saved model and effort (0.172.0).** To change them, the host
  must send them in the `thread_resume` parameters, which hasn't been tested live.
  [Evidence](agent-launch-validation.md#codex-threads)
- **Extra arguments:** they must pass
  [`check_user_args`](permissions-and-probes.md#checking-operator-input). `--` is always
  refused, because tools or an adapter can still add options, such as Claude's resume ID.
  **After custom permission arguments, the first extra argument must be an option.** Some
  options take every bare word that follows. After `--allowedTools Read`, for example, an
  extra `Bash` would allow another tool. A negative number such as `-1` doesn't count as an
  option, because some parsers take it as a value. This also applies to direct launches, even if a
  model or session flag would come in between. There, `--` can also come first where it's
  allowed.
  An unlisted option at the end could still take the next argument as its value. **The
  check finds conflicts. It doesn't show that the CLI accepts an option for this kind of
  launch.** For example, `codex app-server` doesn't list `--add-dir` (0.172.0).
- **Errors:** `Error::Unsupported` means the profile can't apply a choice.
  `Error::InvalidInput` means a value is invalid or conflicts with the launch. It never
  repeats an extra argument.

`Debug` for `RpcLaunchOptions` shows how many extra arguments there are and whether a
model is set, but not their values. **A finished `RpcLaunch` and `RpcSpawnSpec` show every
argument, so don't log them if the extra arguments may be private.** On Unix, the spawn
refuses arguments that contain control characters, including line breaks.

### How the child is started

- **Unix:** spawns via login shell (`<shell> -l -i -c 'exec ...'`, or `<shell> -c` for `sh`) in a new session (`setsid`).
  Its startup files can change the launch's environment. To keep it, use `RpcSpawn` with a
  [`FinalEnv`](permissions-and-probes.md#keeping-the-final-environment-final_env). `RpcChild`
  and all four native adapters accept an `RpcSpawn` or an `RpcSpawnSpec`.
- **Windows:** resolves launcher directly on `env.effective_path()` with `CREATE_NO_WINDOW`.
- **Threads per child:** `stderr`, `reader`, `writer`, plus an on-demand `deadlines` worker started on the first `send_line_tracked` call. All threads are detached on teardown.

### `RpcLimits` Defaults

| Field | Default | Meaning |
| --- | --- | --- |
| `max_stdout_line_bytes` | `8 MiB` | Max raw stdout frame including delimiter. |
| `max_stderr_line_bytes` | `64 KiB` | Max raw stderr frame including delimiter. |
| `max_stdin_line_bytes` | `8 MiB` | Max stdin frame including appended `\n`. |
| `max_pending_stdin_bytes` | `32 MiB` | Queued + active write bytes. |
| `max_pending_stdin_lines` | `1,024` | Queued + active lines (also caps pending receipts). |
| `event_capacity` | `8` | Bounded `Receiver<RpcEvent>` capacity. |

### Writing, Tracked Receipts & Half-Close

- `child.send_line(line)` — queues a line (`\n` appended). Returns `Error::InvalidInput` (if `line` contains `\n`), `Error::InputTooLarge`, `Error::QueueFull`, or `Error::Closed`.
- `child.send_line_tracked(line, deadline: Instant) -> Result<RpcWriteReceipt>`:
  - Enforces an absolute deadline covering queueing, writing, and flushing.
  - Inspect via `receipt.status()`, `receipt.wait()`, or `receipt.wait_until(deadline)`. Dropping a receipt does **not** cancel the write.
  - `receipt.cancel_queued()` withdraws the line if the writer hasn't claimed it yet. `true` means that no byte of it was or will be written: the receipt finishes with `NotWritten(RpcWriteFailure::Cancelled)`, and its queue capacity is free again. `false` means that nothing changed: the writer has claimed the line, the receipt has finished, or the transport is gone.
  - `RpcWriteOutcome`:
    - `Written`: entire line + `\n` written and flushed before deadline.
    - `NotWritten(reason)`: writer never started this line (safe to know nothing was sent).
    - `PossiblyWritten(reason)` (or `_`): writing began; zero, some, or all bytes may have reached the child. **Never automatically resend.**
- `child.close_stdin()` — rejects new sends immediately, finishes accepted lines in FIFO order, then drops stdin while stdout/stderr continue draining.
- `child.reap_observation().status()` — non-blocking direct-child reap evidence (`Pending`, `Reaped`, `Unknown`).
- `child.kill()` / `Drop` — tears down process group/tree and reaps bounded at ~2 s.

The default output queue retains at most 64 MiB of raw stdout frames (8 × 8 MiB).
Lossy UTF-8 decoding can expand these strings up to threefold, in addition to the
reader frame and other buffers. Input budgets include active writes. When customizing
frame sizes, also review queue byte budgets and event counts. These limits are library
resource policy, not vendor protocol maxima.

Set `spec.trace_stderr = true` to log stderr alone. Full `spec.trace = true` also logs
stdin/stdout payloads and command arguments. Both default to false; either stderr
opt-in can expose sensitive diagnostics.

### `RpcEvent` & Transport Errors

- `RpcEvent::Line { id, seq, line }` — one decoded stdout line (trailing `\n` then `\r` stripped).
- `RpcEvent::StdinError { id, kind }` — stdin I/O failed; pending write receipts settle and new input is refused, but stdout/stderr keep draining toward `Exit`. A terminal event that wins the race may suppress this notification.
- `RpcEvent::Error { id, error: RpcTransportError }` — terminal error (`LineTooLong`, `InvalidUtf8`, `WriteDeadlineExceeded`, `Io`). No `Exit` follows; drop or kill the child.
- `RpcEvent::Exit { id, stderr_tail }` — natural stdout EOF without teardown or terminal transport failure; `stderr_tail` retains up to 32 lines / 4 KiB. This event carries no exit code: poll `child.try_wait()` separately; stdout may close while the child still runs.

`Exit` and `Error` are terminal and disconnect the receiver after buffered events drain.
Teardown disconnects without synthesizing either event. An oversized stderr line is
replaced immediately when the limit is exceeded by `[agent-link: oversized stderr line dropped]`;
the rest of that line is discarded with bounded memory, then later lines resume.
Oversized stdout and genuine stderr read failures remain terminal errors.
`StdinError` may leave a live child and its output open indefinitely; enforce a host
lifecycle deadline and explicitly drop or kill the child when it is no longer needed.

Codex/ACP make observed input closure sticky across host calls. New ordinary/control
requests return `Transport(crate::Error::Closed)`; approval replies return `StaleApproval`
without consuming tokens or reserving capacity. `snapshot().failure` remains unset
until a genuine terminal condition. Incoming native responses/events and existing
request/approval deadlines remain active; automatic replies that can no longer be
written are skipped. Closure is observed asynchronously, not atomically with the child
closing its pipe.

---

## Portable Event Projection (`portable`)

Enabled automatically whenever `codex`, `acp`, `claude`, `pi`, or `transcript` is enabled.

`portable::EventV1` (`EventV1::VERSION == 1`) provides a conservative cross-provider observation alongside optional raw native JSON:
- `context: EventContext`: `provider` (`Provider::Codex | Acp | Claude | Pi`), `generation: SessionId` (local, never a resume token), `seq: u64` (transport line sequence), optional `session_id`, `turn_id`, `item_id`, `request_id: Option<RequestId>` (`String` vs `Number`). Missing IDs stay `None`.
- `native_method: String`
- `kind: EventKind`:
  - `SessionStarted`, `TurnStarted`, `TurnCompleted { status: CompletionStatus }` (`Completed`, `Interrupted`, `Failed`, `Unknown`)
  - `Text { text, update: TextUpdate, phase: TextPhase }` — `Delta` appends; `Replace` replaces accumulated item text; `Commentary` / `Final` / `Unknown`
  - `Tool { tool: ToolKind, state: ItemState }` (`Command` | `FileChange`, `Started` | `Completed`)
  - `Usage(Usage)` — `total: TokenUsage`, `last: TokenUsage`, `model_context_window: Option<u64>` (do **not** sum cumulative updates)
  - `ApprovalRequested`, `ApprovalResolved`, `Other`

The native adapters default to `NativeEvents::Retain` and accept `NativeEvents::Omit` through their options (`spawn_with_options`, or `pi::Options`) to discard raw event envelopes while keeping snapshots, outcomes, and approval or dialog details.

---

## Codex App-Server (`codex`)

Enable `codex` (implies `rpc`, adds `serde_json`). Manages **one root thread per connection** over owned strict-UTF-8 stdio. Runnable example: [`examples/codex_app_server.rs`](../examples/codex_app_server.rs).

### Lifecycle & Methods (`CodexAppServer`)

1. `CodexAppServer::spawn(spec, CodexLimits::default())` or `spawn_with_options(spec, CodexOptions)` -> `(app, events)`.
2. `app.initialize(name, version, deadline)` -> `RequestTicket` (automatically queues `initialized` notification on success).
3. `app.thread_start(params, deadline)` or `app.thread_resume(thread_id, params, deadline)`.
   - `thread_resume` requires turn history: omit `excludeTurns` or set it to `false` (passing `true` or non-boolean fails with `InvalidInput`).
   - `app.model_list(cursor, page_size, deadline)` asks for one page of models. It needs `initialize` but no thread, and starting it never blocks or changes a thread or turn. Each page's known fields are checked before it's returned. **If it isn't answered in time, or its page is invalid, that ends only its own ticket:** the outcome is `OutcomeUnknown` with `Failure::DeadlineExceeded` or `Failure::Protocol`, `app.failure()` stays unset, and any turn continues. If the request isn't fully written by its deadline, the connection still ends. Pass each `nextCursor` back exactly as it is, and stop if one repeats: this doesn't follow pages or limit them. [`probe_models`](permissions-and-probes.md#looking-up-models-probe_models) does both.
4. `app.turn_start(text, deadline)`, `app.turn_steer(expected_turn_id, text, deadline)`, `app.turn_interrupt(expected_turn_id, deadline)`.
5. Poll `events.recv_until(deadline)` for `CodexEvent { generation, seq, portable, native, approval }`.
6. Check `app.snapshot()` (`initialized`, `server`, `thread_id`, `thread`, `active_turn`, `last_turn`, `last_usage`, `failure`) and `app.failure()`.

### Key Contracts

- **Turn guards & replayed approvals:** `turn_start` fails with `CodexError::Busy` while `active_turn` is present or an active resume awaits turn identification. Replayed approvals count as active-turn evidence. `turn_steer` and `turn_interrupt` require the observed active turn ID (`CodexError::TurnMismatch` otherwise).
- **Subagents:** notifications for non-root threads share `events` without modifying `snapshot()`; route by `event.portable.context.session_id`. Non-root approval requests are rejected with `-32601` (`approval: None`).
- **Approvals:** `Approval::request()` exposes immutable `ApprovalRequest` (`context`, `id`, `method`, `params`, `deadline`, and `.decisions()`). Call `approval.respond(decision)` (`"accept"`, `"acceptForSession"`, `"decline"`, `"cancel"`, or offered amendment objects).
  - Terminal results/notifications invalidate pending approvals for that turn.
  - Answering an expired token returns `Err(CodexError::StaleApproval)` **and** stops the connection with `Failure::ApprovalExpired`.
  - Answering an unoffered decision returns `Err(CodexError::InvalidDecision)` **and** stops the connection with `Failure::Protocol`.
- **Budgets (`CodexLimits`):** `max_frame_bytes` 8 MiB, `pending_requests` 32 / 32 MiB, `control_capacity` 8 / 32 MiB, `approvals` 16 / 16 MiB, `events` 64 / 32 MiB, `approval_timeout` 300 s, `control_timeout` 10 s. Event queue saturation stops the connection with `Failure::ConsumerLagged`.

---

## Agent Client Protocol (`acp`)

Enable `acp` (implies `rpc`, adds `serde_json`). Implements a bounded **stable-v1** JSON-RPC 2.0 subset (`protocolVersion: 1`, `clientCapabilities: {}` — no delegated fs/terminal methods; unsupported reverse requests receive `-32601`). Runnable example: [`examples/acp_prompt.rs`](../examples/acp_prompt.rs).

### Google Antigravity CLI

Install `agy` and configure authentication for the account or API key available to
the child process. Enable `acp` and look up `ProfileRegistry::builtin().get("antigravity")`.
Use its `rpc_launch_with_options` to build the launch for `RpcSpawnSpec`, then
call `AcpClient::spawn`. A successful install probe or ACP initialization leaves
authentication unconfirmed. The measured signed-out server initialized successfully
and returned a native authentication error when creating a session.
[Google's authentication guide](https://antigravity.google/docs/install?tab=cli)

The default launches `agy acp --dangerously-skip-permissions`. Select
`Permissions::AgentDefault` for the CLI's native policy, or `Permissions::Custom`
for explicit arguments and environment. With native policy, handle permission
requests through `AcpEvent::permission`. The profile offers no MCP attachment
mapping. To restore, start a fresh ACP client using the same configuration and
working directory, initialize, and send `session_resume` or `session_load` with
the exact saved session ID. Each method requires its advertised capability.
The launch options `resume` and `probe` leave the Antigravity command unchanged.
Every launch [turns off automatic updates](permissions-and-probes.md#automatic-updates).

To choose a model, effort or mode, use the [session's own options](#acp-models-and-modes).
In a sandboxed session with a dummy key, Antigravity 1.5.20
[accepted and reported changes to all three](antigravity-validation.md#models-effort-and-modes-1520).
**No prompt was sent, so that doesn't show that a turn uses them.** The session's mode was
`default` even with `--dangerously-skip-permissions`, so it doesn't show whether a session
has full access. How the two work together isn't known, so **don't rely on a mode to
restrict a session that was launched with that option.**

The runnable example performs a real model turn with the default unattended policy.

```text
cargo run -p agent-link --example acp_prompt --features acp -- antigravity
```

[Antigravity 1.5.17 local-peer evidence and reproduction](antigravity-validation.md)

### OpenCode

`opencode acp` starts OpenCode's ACP server, with its own private server in a separate
process. Build the launch from `ProfileRegistry::builtin().get("opencode")`. **2.4.2 ignores
the profile's `OPENCODE_PERMISSION`,** so for full access `agent-link-config` adds a V2 rule
to `OPENCODE_CONFIG_CONTENT` ([starting an instance](workspace-crates.md#starting-an-instance)).
Other rules can still override it.

What OpenCode 2.4.2 did on macOS arm64 ([results](agent-launch-validation.md#opencode-sessions)):

- **Restoring:** it advertised both `session/resume` and `session/load`, restored the exact
  session with each, and rejected a made-up ID. Its docs require the session's own folder.
  The launch's `resume` option adds nothing.
- **Permissions:** requests offered `allow_once`, `allow_always` and `reject_once`, in that
  order. Choose by `kind`, never by ID, label or position. After a `cancelled` answer, the
  main session's turn ended as `cancelled`, but a subagent's turn still ended with
  `end_turn`, **so a completed turn can include a refused request.**
- **Subagents:** a subagent's own updates and requests have the main session's ID and an
  `_meta["opencode/child-session"]` mark (on the update, or on the request's `toolCall`).
  The adapter keeps native messages by default, so a host can tell them apart. Older
  versions didn't forward a subagent's request at all, so always keep a turn deadline.
- **Models:** model and effort config options were offered, but no check changed one. Leave
  them alone until a check shows that a turn uses the change.

### Lifecycle & Methods (`AcpClient`)

1. `AcpClient::spawn(spec, AcpLimits::default())` or `spawn_with_options(spec, AcpOptions)` -> `(client, events)`.
2. `client.initialize(name, version, deadline)` -> negotiates `protocolVersion: 1`.
3. One session per connection (all require an **absolute** `cwd`):
   - `client.session_new(cwd, deadline)`
   - `client.session_load(session_id, cwd, deadline)` (requires `agentCapabilities.loadSession == true`)
   - `client.session_resume(session_id, cwd, deadline)` (requires `agentCapabilities.sessionCapabilities.resume` object; never falls back to `session/new`)
   - Then, if needed, `client.session_set_config_option(config_id, value, deadline)` or `client.session_set_mode(mode_id, deadline)`. See [models and modes](#acp-models-and-modes).
4. `client.prompt(text, deadline)` (one outstanding prompt at a time; completes only on native `session/prompt` response, not updates).
5. `client.cancel(deadline)` — cooperative `session/cancel` notification that atomically revokes pending permissions with `cancelled` outcomes; the prompt stays active until its own response arrives.
6. `Permission` tokens in `AcpEvent::permission`: read `perm.request()`, `perm.request_id()`, `perm.origin()`, `perm.deadline()`, then call `perm.select(option_id)` or `perm.cancel()`. Unlike Codex, passing an invalid `option_id` returns `Err(AcpError::InvalidDecision)` without consuming the token or closing the connection.

<a id="acp-models-and-modes"></a>

### Models, effort and modes

An agent lists its choices when a session is created, loaded or resumed, and can change them
later. `client.snapshot()` has the latest ones in `config_options` and `modes`, in ACP's own
format. This sets a model:

```rust
let snapshot = client.snapshot();
let option = snapshot.config_option("model").ok_or("no model option")?;
let id = option["id"].as_str().ok_or("invalid model option")?;
let ticket = client.session_set_config_option(id, "model-id", deadline)?;
// Wait for the ticket. Only `RequestOutcome::Response` means that the agent accepted it.
```

- **Finding an option:** `config_option` finds the first one in a category. `model`,
  `thought_level` (effort) and `mode` are the usual ones. Categories are only hints in ACP,
  so an agent can leave them out. Check the whole list before deciding that there's no such
  option. `options` can be a flat list or a list of groups.
- **Only offered choices are sent.** Anything else returns `AcpError::NotOffered`, even if
  the agent would accept it, such as an old model ID. Only `select` options are supported.
  Boolean options aren't, and the client doesn't tell agents that it supports them.
- **One change at a time:** until the agent answers, another change or a new prompt returns
  `AcpError::Busy`, so a new turn can't start with the old setting. You can make a change
  during a turn, but ACP doesn't say whether it affects that turn. As with any request, a
  missed deadline ends the connection.
- **Read the snapshot again after each change.** The agent answers a config change with its
  whole list, and a new model can offer different efforts. Values are stored before the
  ticket settles or the update's event is published. An error changes nothing.
- **Modes:** ACP is replacing modes with config options. If there's a `mode` option, set
  that instead of using `session_set_mode`. The client never copies a change from one to
  the other. **A mode can change which actions need permission.**
- **Unknown values:** if a report is invalid, that field becomes `None`, because the old
  values may be wrong. The session continues. The agent can report a full list of options
  again at any time, but modes only when a session is created, loaded or resumed.

A completed prompt ticket can coexist with unread text events. When displaying the
answer, continue draining through that prompt's matching response event, then check the
ticket outcome. Keep a finite deadline and report stream failure or timeout.

With `tools`, attached MCP definitions are included in session new/load/resume requests.
HTTP definitions require the initialized agent's `mcpCapabilities.http`; unadvertised
support is refused before admission. Without attachments the MCP list remains empty.

---

## Claude Stream-JSON (`claude`)

Enable `claude` (implies `rpc`, adds `serde_json`). Implements Claude's persistent custom control protocol (not JSON-RPC). Runnable example: [`examples/claude_session.rs`](../examples/claude_session.rs).

### Launch & Lifecycle (`ClaudeSession`)

1. Build launch flags with `claude::launch(&Permissions::Unattended, stdio_approvals)`:
   - To choose a program, model, effort or extra arguments, use
     `claude::launch_with_options(&options, stdio_approvals)`. It takes the
     [RPC launch options](#choosing-the-program-model-and-extra-arguments). With none of
     them set, it returns the same launch. **It never adds a resume argument**, so `resume`
     and `probe` change nothing. It also refuses `--` in the permission arguments, because
     the resume ID is added last and would become a prompt.
   - Adds `--output-format stream-json --input-format stream-json --verbose`, unattended `--permission-mode bypassPermissions`, and optionally `--permission-prompt-tool stdio`. (Note: bypass mode or CLI rules may still shadow tool ask prompts.)
2. `ClaudeSession::spawn(spec, Limits::default(), resume)` or `spawn_with_options(spec, Options, resume)` -> `(session, events)`:
   - Rejects conflicting CLI resume flags (`--resume`, `--continue`, `-r`, `-c`, etc.) in `spec.launch.args`.
   - When `resume: Some(id)` is passed, appends `--resume=<id>` and blocks `send`/`interrupt` until `initialize` succeeds and matching `session_id` is observed. If Claude reports its ID only after the first message, this strict check never lets one through. [The other check](#checking-a-resumed-sessions-id-resumecheck) does.
   - With a resume ID, it also refuses a `--` anywhere in `spec.launch.args` with `Error::InvalidInput`, before starting anything. After `--`, Claude would read the resume argument as a prompt for a new session. This applies to `spawn_resumed` too, and to launches that a host builds itself rather than with `launch_with_options`.
3. `session.initialize(deadline)`, `session.send(text, uuid, deadline)`, `session.interrupt(deadline)`.
   - Claude's interrupt names no turn. A message sent after `interrupt` enters the transport after it, even while another control frame is being written, so the interrupt never stops that message's turn.
   - Turn `result` envelopes never close stdin (`Snapshot::last_result` commits before event publication).
   - `Limits` defaults: `frame_bytes` 8 MiB, `pending` 16 / 32 MiB, `control_pending` 4 / 32 MiB, `approvals` 8 / 16 MiB, `events` 64 / 32 MiB, `tasks` 16 / 1 MiB, **`approval_timeout` 60 s**.
   - `Approval::respond(updated_input, denial)`: supply either a JSON object `Some(&obj)` for `updated_input` OR `Some(message)` for `denial` (`None, None` sends a host denial).

### Checking a Resumed Session's ID (`ResumeCheck`)

`ClaudeSession::spawn_resumed(spec, options, id, check)` resumes a session like
`spawn_with_options`, with a choice of when its ID is checked. With both checks, a
different ID ends the session with `Failure::Protocol`, whenever it arrives.

- **`ResumeCheck::BeforeInput` (strict):** the default, and what `spawn` and
  `spawn_with_options` always use. No message or interrupt is sent before the expected ID
  arrives. It has no time limit, so the host must set its own.
- **`ResumeCheck::AfterFirstInput`:** accepts one message before the ID arrives. Until the
  expected ID arrives, a second message or an interrupt returns `Error::InvalidInput`. A
  message that is refused for another reason, such as its size, doesn't count. If the ID
  arrives before any message, it's checked then, and everything works as usual.

With `AfterFirstInput`, the session also ends in these cases:

| What happens before the expected ID arrives | Failure |
| --- | --- |
| A result arrives. It can carry the ID itself. Otherwise, it's never reported as a completed turn, and `Snapshot::last_result` isn't set. | `Failure::Protocol` |
| The first message's deadline passes. **Allow time for Claude to report its ID, not just for the write.** | `Failure::Deadline` |
| Claude exits. | `Failure::Eof` |

**If the session fails, the first message may already have been sent, even to the wrong
session.** Its ticket can be `Outcome::Written` before the ID is checked, so check
`failure()` too. Treat the message as sent, unless its ticket has
`may_have_been_written: false`. `agent-link` never resends it, and hosts shouldn't either.
Until the ID is checked, events without an ID can still arrive, and approval requests work
as usual.

**Which to use:** with `--safe-mode`, Claude 2.1.332 reported its ID only after the first
message. In the same test with normal settings, a hook reported it before any message. The
order depends on settings, so don't rely on either one. `AfterFirstInput` accepts both.
[Evidence](agent-launch-validation.md#claude-sessions)

### Claude Results

`Outcome::Written` confirms the input write. To report a successful turn, consume
its native result and require a successful terminal status. Timeout or disconnection
before that result, and failed or unknown result statuses, must not be reported as
success or trigger an automatic resend. A later EOF does not erase an already
observed successful result.

---

## Pi RPC (`pi`)

Enable `pi` (implies `rpc`, adds `serde_json`). `pi::PiSession` drives one `pi --mode rpc`
process: one JSON record per LF-terminated line (a trailing CR is accepted), strict UTF-8,
and frames shorter than `Limits::max_frame_bytes`. The Pi profile declares
`RpcProtocol::PiRpc`, so the [session facade](sessions.md) drives this adapter for the
built-in `pi`: it sends `get_state` as its handshake, ends each turn at the run's
`agent_settled` (or at a prompt's response when no run started), sends `abort` for
`interrupt` and turns each dialog into a `session::SessionDialog`, which no approval policy
answers affirmatively. Use the adapter directly for what the facade doesn't cover, such as
`Resume::file`, `Snapshot` or a dialog's native token.

### Launch & Lifecycle (`PiSession`)

1. Build the launch with `pi::launch_with_options(&options)`: `pi --mode rpc` with the
   [RPC launch options](#choosing-the-program-model-and-extra-arguments). **It never adds
   `--continue`**, because "the most recent session" isn't an exact identity, so `resume`
   changes nothing. `probe` adds `--no-session`, as the profile does: that session has an
   ID but no file, and can't be resumed.
2. `PiSession::spawn(spec, Options::default())` or
   `PiSession::spawn_resumed(spec, options, Resume::id(..) | Resume::file(..))` returns
   `(session, events)`. Before anything starts, it checks the budgets and refuses
   `--continue`, `-c`, `--resume`, `-r`, `--session`, `--session-id` and `--fork` in the
   launch's arguments, also as `--name=value`. A resumed spawn also refuses `--no-session`
   and `--`. Errors never repeat the refused value. Profile launches with `resume` set
   (`RpcLaunch::for_profile`) contain `--continue`, so they are refused too.
3. `get_state(deadline)`, `prompt(text, deadline)`, `abort(deadline)` and
   `abort_run(prompt_id, deadline)` return a `Ticket`.
   Each command has an ID that the adapter chooses, and Pi's response with that ID
   settles it. Pi handles commands concurrently, so responses can arrive in any order.
   Aborts and dialog replies have their own lane, written before queued prompts.
4. `close()` or `Drop` settles every ticket at once, revokes dialogs and ends the event
   stream after its queued events. Every `close()` returns with the tickets settled, also
   one that races another close or the session's own failure. The dispatcher then kills and reaps the process tree,
   as the other adapters do. Pi's own orderly shutdown, closing its input, waits for
   pending work without a bound, so it isn't used. Pi writes each session entry as it
   happens, so nothing it saved is lost. To end a run cleanly first, `abort` and wait for
   its turn end.

| Outcome | Meaning |
| --- | --- |
| `Response(record)` | `success: true`, with the whole record. For a prompt this means accepted, not finished: see `Outcome::disposition()` |
| `CommandError(record)` | `success: false`: Pi refused the command, for example a prompt while a run is active. Pi's error text stays in the record, never in errors or `Debug`. **A refused prompt started no run, but something may have happened:** Pi 1.8.0 runs extensions' input handlers before it checks the model, its credentials and the active run |
| `Written` | A dialog reply was flushed. Pi sends nothing back |
| `NotSent(failure)` | No byte was written |
| `RunEnded` | An `abort_run` whose run had ended before the writer took the abort. Nothing was sent, and the session goes on |
| `OutcomeUnknown { failure, write }` | No response arrived, and Pi may have acted on the command. Never resend it automatically |

### Turns

A prompt's response reports a `PromptDisposition`: `Started` (a run began; wait for its
turn end), `Handled` (an extension command or input handler consumed it; no run starts),
`Queued` (not expected, because the adapter never sends `streamingBehavior`) or `Unknown`.
Pi writes a `Started` response before that run's `agent_start`, and doesn't start a new run
until the previous one's `agent_settled` was written. So `Snapshot::run_prompt` names the
prompt request (`Ticket::id`) that started the active run. It's `None` while idle and for a
run that something else started, such as an extension.

**A dialog can come before the response:** an extension's input handler or command can ask
a question first, and Pi answers the prompt only once that dialog is resolved. The
prompt's deadline bounds that wait too, so if a person answers dialogs, leave time for
that answer.

**`Handled` doesn't mean that an extension command worked.** Pi 1.8.0 answers a prompt
whose command handler threw as `Handled`, after an `extension_error` record with
`event: "command"`. `Response::command_failure` on the prompt's response in the event
stream is then `CommandFailure::Reported`: the adapter read that record while the prompt
was written and unanswered. **That record names no request.** If several prompts were
unanswered when it arrived, each of them gets `CommandFailure::Indeterminate`, because the
failed command can be any of theirs. Send one prompt at a time to avoid that.

| Pi record | `EventKind` |
| --- | --- |
| `agent_start` while no run is active | `TurnStarted`; another one in the same run (a retry or continuation) is `Other` |
| `agent_settled` | `TurnCompleted { status }`, see below |
| `agent_end`, `turn_start`, `turn_end`, retries, compaction, queue and other records | `Other` |
| `message_update` with `text_delta` / `text_end` inside an assistant message | `Text` (`Delta`, or `Replace` with the block's whole text), item `"<message>:<contentIndex>"` |
| `tool_execution_start` / `_end` of `bash` or `powershell` | `Tool { Command, Started / Completed }`, item `toolCallId` |
| `tool_execution_start` / `_end` of `edit` or `write` | `Tool { FileChange, .. }`, item `toolCallId` |
| any other tool record, thinking and tool-call blocks | `Other` (tool records keep `toolCallId` as the item) |
| a response to this session's command | `Other`, with `Event::response` and the request ID |
| `extension_ui_request` | `Other`, with `Event::dialog` for the four dialog methods |

**`agent_end` is never the turn end:** retries, overflow recovery, compaction and queued
messages can follow it. `agent_settled` with `aborted: true` is `Interrupted`. Otherwise the
status follows the last assistant message's `stopReason` in the run, as Pi's own outcome
does: `stop`, `length` or `toolUse` is `Completed`, `error` is `Failed`, `aborted` is
`Interrupted`, and anything else, or none, is `Unknown`. A run ends on `toolUse` when every
result of its last tool batch says `terminate`, as a final structured-output tool's does:
Pi then skips the follow-up response. A provider failure after acceptance therefore ends
the turn as `Failed`, while the prompt's ticket stays `Response`.

Pi's records name no message, so a text item is the adapter's own
`"<assistant message number>:<contentIndex>"`, unique within the connection. No turn ID is
invented. Usage isn't projected: Pi reports it per assistant response, not as the session
totals that `portable::Usage` needs, so it stays in the native record. Tool categories
come from the built-in tool names, which an extension can replace.

`abort` is answered only once the session is idle, after the run's `agent_settled`, so its
deadline must leave time for the run to stop. **It names no run:** Pi stops whichever run
is active, including one that an extension started.

If only your own prompt's run may be stopped, use `abort_run(prompt_id, deadline)` with
the prompt's `Ticket::id`. It's admitted only while `Snapshot::run_prompt` names that
prompt (`PiError::InvalidState` otherwise). If the run's `agent_settled` arrives before
the transport's writer has taken the abort, the adapter writes nothing, and the ticket
settles as `Outcome::RunEnded`. It withdraws the abort in the same step that records the
run's end, before `Snapshot::running` changes or the record's event is published, so no
later run can get it. That includes an abort that already waits in the transport's queue
behind another write that the pipe holds up: the adapter withdraws it there. Checking `run_prompt` yourself and then calling
`abort` doesn't give you that: the run can end, and an extension's can start, between the
two calls or while the abort waits for the pipe.

**One race is left, and nothing sent to Pi can close it.** Once the writer has taken the
abort, Pi stops whichever run is active when it reads it. If your run settles and another one starts
in that time, the other run is aborted. The adapter only learns of both from the records
that Pi sends afterwards.

### Session Identity and Resume

The first successful `get_state` binds `Snapshot::session_id` and `session_file`, and every
later one must report the same ones. Pi announces no session change in RPC mode, so a
different one, for example after an extension switched sessions, ends the session with
`Failure::SessionMismatch`. The `get_state` ticket still settles with Pi's response, after
the failure is set.

**An event names the bound session only while Pi is known to be in it.** An extension
command can switch sessions and write before Pi answers its prompt, so
`event.portable.context.session_id` is `None`:

- while a prompt is on its way or unanswered, because the adapter can't tell an extension
  command from any other prompt;
- after a prompt that Pi answered as `handled`, or with a disposition that the adapter
  doesn't know (`PromptDisposition::Unknown`: missing, or a value it doesn't know), until
  a `get_state` that was sent after that response reports the bound session again.

A response that says `started` or `queued`, or refuses the prompt, shows that no command
ran, and the events after it name the session again. An unknown disposition shows nothing,
so it is treated as possibly `handled`. Pi answers a prompt before its run's first record,
so a run's own events are named. **After a `handled` or unknown prompt, send `get_state`
once its response has arrived, and don't save unnamed events under the bound session's
ID.** A `get_state` that was already on its way when that response arrived settles
nothing: Pi handles commands concurrently and can have answered it before the command
switched. `Snapshot::session_id` keeps the bound ID throughout.

`spawn_resumed` appends `--session` with the file or ID last. Prompts and aborts return
`PiError::InvalidState` until a `get_state` reports exactly that ID (and file). Nothing
falls back to another session:

| Pi's behavior | Result |
| --- | --- |
| An ID that only starts another session's ID | `SessionMismatch` |
| A file that doesn't exist: Pi starts a new session there | `SessionMismatch` |
| An ID found only in another project: Pi asks on its terminal whether to fork it | the session ends (`Eof` or `Protocol`) |
| An ID that isn't found anywhere | `Eof` |

`Resume::id` takes only IDs that Pi reads as IDs (ASCII letters, digits, `.`, `_` and `-`,
starting and ending with a letter or digit, not ending in `.jsonl`). `Resume::file` needs an
absolute path spelled as Pi reports it, because it is compared as text. **Pi saves a
session's file with its first message**, so a session without one can't be resumed. Pi runs
a resumed session in the folder recorded in it.

### Extension Dialogs

`select`, `confirm`, `input` and `editor` requests carry a single-use `Dialog`. They are
`Other`, not `ApprovalRequested`: their meaning is the extension's, and nothing is inferred
from a title or option. `select(option)` must name one of the offered options, and
`confirm(bool)`, `answer(text)` and `cancel()` must fit the dialog's kind. A wrong answer
returns `PiError::InvalidAnswer` and keeps the token; a used, expired or closed one returns
`StaleDialog`. Notifications, status, widgets, titles, editor text and unknown methods are
plain `Other` events, because Pi waits for no answer.

A dialog's token expires at the earlier of Pi's `timeout` and `Limits::dialog_timeout`
(5 minutes), counted from its arrival. Pi resolves a dialog with its own timeout itself.
For any other, the adapter queues Pi's cancellation (`cancelled: true`) even if aborts
or host replies fill the control queue. Until written, it occupies the expired dialog's
slot and counts its serialized bytes against `dialog_bytes`. `Snapshot::expired_dialogs` counts expired dialogs. A reply's ticket proves
only the write: Pi ignores a reply to a dialog that it already resolved, for example after
an abort.

### Limits and Failures

`Limits` defaults: `max_frame_bytes` 16 MiB (Pi's `agent_end` carries every message of its
run), `pending_requests` 16 / 32 MiB, `control_capacity` 8 / 32 MiB, `dialogs` 8 / 16 MiB,
`dialog_timeout` 5 min, `control_timeout` 10 s (dialog reply writes), `events` 256 / 64 MiB.
All of them are checked before spawning. The byte budgets count every copy of an ID that
the adapter keeps beside a record: a dialog's ID counts twice against `dialog_bytes` (in
its request and as the registry's key), and against `event_bytes` once more for its token.

`Failure` is sticky and readable without events: `Closed`, `Eof`, `Transport(detail)` (an
oversized or invalid UTF-8 record, for example), `WriteFailed` (a write that failed for
another reason than its deadline), `DeadlineExceeded` (a command not written and answered
by its deadline, whether the transport or the adapter notices first), `ConsumerLagged` (unread or dropped events),
`Overloaded`, `Protocol` (a record that isn't a JSON object, a response without an ID, such
as Pi's parse error, a response that doesn't match its command, or an invalid dialog) and
`SessionMismatch`. Once Pi's input has closed, new commands return
`PiError::Transport(Error::Closed)` while Pi's remaining output is read.

---

## Validation Evidence

The native adapters have pinned synthetic protocol and offline pipe coverage. These fixtures establish the implemented subset; they do not establish authenticated model execution, universal provider interoperability, or Windows native runtime behavior. The session facade's own evidence is in [Unified Sessions](sessions.md#validation-evidence).

| Adapter | Pinned evidence | Scope |
| --- | --- | --- |
| Codex | [Provenance](../tests/fixtures/codex-app-server/provenance.json) and [v2 projections](../tests/fixtures/codex-app-server/v2.json), revision `b1573f102413e96a6481087922bf425231222dee` | Authored protocol projections and fake-peer lifecycle tests; no complete upstream schema or live-turn claim. `model/list` uses the [made-up 0.172.0 sample](../tests/fixtures/model-lookup/README.md) instead, whose format comes from a live lookup. |
| ACP | [Stable-v1 projections](../tests/fixtures/acp/stable-v1.json), schema crate 1.17.0 and Rust SDK 5.2.0 | Supported methods, routing, modes and config options, permissions, and failure paths against an offline peer. |
| Pi | [Provenance](../tests/fixtures/pi-rpc/provenance.json) and [records](../tests/fixtures/pi-rpc/records.json), after Pi 1.8.0's documents and type definitions (`pi::PROTOCOL_REVISION`) | Made-up records and fake-peer tests of the subset, the order of responses and runs, identity checks and dialogs. No Pi process was started, and no live interoperability is claimed. |
| Claude | [Fixture provenance](../tests/fixtures/claude-stream-json/README.md), Python SDK 0.2.182 / bundled CLI pin 2.1.325 | Synthetic control envelopes and persistent fake-peer sessions. When a resumed session reports its ID was [checked live](agent-launch-validation.md#claude-sessions) with 2.1.332 on macOS arm64. With `--safe-mode`, it was after the first message. With normal settings, the check saw only a hook's early ID and sent no message. `ResumeCheck::AfterFirstInput` has only been tested with a fake peer. |

Profile screen captures and the [permission launch checks](permission-validation.md) provide separate operation-scoped evidence. A successful launch or probe does not certify native turn handling.

---

## Native Approval Callbacks (`approvals`)

Enable `approvals` alongside `codex`, `acp`, or `claude` to run opt-in approval callbacks on a fixed bounded thread pool without blocking protocol dispatchers.

```rust
use std::time::{Duration, Instant};
use agent_link::approvals::{CodexDecision, Executor, Limits};

let executor = Executor::new(Limits::default())?; // 2 workers, 32 requests, 1 MiB payload budget
// Inside your event loop, when `event.approval` is `Some(token)`:
let deadline = Instant::now() + Duration::from_secs(30);
let ticket = executor.codex(token, deadline, |req| {
    // Inspect req.method, req.params, req.decisions()
    CodexDecision::Decision(serde_json::json!("decline"))
})?;
```

- **Submit methods:** `executor.codex(...)` (`CodexDecision::Decision | Cancel | Delegate`), `executor.acp(...)` (`AcpDecision::Select | Cancel | Delegate`), `executor.claude(...)` (`ClaudeDecision::Allow | Deny | Delegate`).
- **Delegation:** `Delegate` sends no reply and settles `Outcome::Delegated`. Keep a clone of the native token before calling `executor.<provider>(...)` if your callback might delegate.
- **Safety:** Callback panics and invalid decisions fall back to conservative cancel/deny (never auto-allow). Effective deadline is `min(host_deadline, capability_deadline)` including queue wait. Hung Rust callbacks retain their worker and admission capacity until they return; `ticket.cancel()` and `executor.close()` settle tickets independently without waiting on hung callbacks.
