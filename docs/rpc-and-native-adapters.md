# Headless Stdio (`rpc`) & Native Protocol Adapters

This chapter covers the layer beneath the [unified session facade](sessions.md): the generic line transport (`rpc`), versioned portable events (`portable`), the three bounded native adapters (`codex`, `acp`, `claude`), and opt-in approval callbacks (`approvals`).

**To drive Codex, Claude or an ACP agent, start with [Unified Sessions](sessions.md).** Its
`session::Session` gives every profile with a native protocol one code path: the handshake,
readiness, turn ends, approvals and resume. It runs on the adapters described here, whose
semantics, limits and evidence it keeps. Use an adapter directly for what the facade
doesn't cover, or reach it from a running session with `Session::native`. Use `rpc` for a
CLI without a native adapter, such as `pi`.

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
  and all three native adapters accept an `RpcSpawn` or an `RpcSpawnSpec`.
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

Enabled automatically whenever `codex`, `acp`, `claude`, or `transcript` is enabled.

`portable::EventV1` (`EventV1::VERSION == 1`) provides a conservative cross-provider observation alongside optional raw native JSON:
- `context: EventContext`: `provider` (`Provider::Codex | Acp | Claude`), `generation: SessionId` (local, never a resume token), `seq: u64` (transport line sequence), optional `session_id`, `turn_id`, `item_id`, `request_id: Option<RequestId>` (`String` vs `Number`). Missing IDs stay `None`.
- `native_method: String`
- `kind: EventKind`:
  - `SessionStarted`, `TurnStarted`, `TurnCompleted { status: CompletionStatus }` (`Completed`, `Interrupted`, `Failed`, `Unknown`)
  - `Text { text, update: TextUpdate, phase: TextPhase }` — `Delta` appends; `Replace` replaces accumulated item text; `Commentary` / `Final` / `Unknown`
  - `Tool { tool: ToolKind, state: ItemState }` (`Command` | `FileChange`, `Started` | `Completed`)
  - `Usage(Usage)` — `total: TokenUsage`, `last: TokenUsage`, `model_context_window: Option<u64>` (do **not** sum cumulative updates)
  - `ApprovalRequested`, `ApprovalResolved`, `Other`

All three native adapters default to `NativeEvents::Retain` and accept `NativeEvents::Omit` via `spawn_with_options` to discard raw event envelopes while keeping snapshots, outcomes, and approval details.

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

## Validation Evidence

The native adapters have pinned synthetic protocol and offline pipe coverage. These fixtures establish the implemented subset; they do not establish authenticated model execution, universal provider interoperability, or Windows native runtime behavior. The session facade's own evidence is in [Unified Sessions](sessions.md#validation-evidence).

| Adapter | Pinned evidence | Scope |
| --- | --- | --- |
| Codex | [Provenance](../tests/fixtures/codex-app-server/provenance.json) and [v2 projections](../tests/fixtures/codex-app-server/v2.json), revision `b1573f102413e96a6481087922bf425231222dee` | Authored protocol projections and fake-peer lifecycle tests; no complete upstream schema or live-turn claim. `model/list` uses the [made-up 0.172.0 sample](../tests/fixtures/model-lookup/README.md) instead, whose format comes from a live lookup. |
| ACP | [Stable-v1 projections](../tests/fixtures/acp/stable-v1.json), schema crate 1.17.0 and Rust SDK 5.2.0 | Supported methods, routing, modes and config options, permissions, and failure paths against an offline peer. |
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
