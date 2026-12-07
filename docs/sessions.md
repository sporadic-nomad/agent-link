# Unified Sessions (`session`)

Enable `session` to drive Codex app-server, ACP agents (OpenCode, Antigravity), Claude
stream-json and Pi's RPC mode through one API. `session::Session` starts an agent from its
profile, performs the handshake, reports readiness once, starts one turn per `send`, marks
the event that ends it, turns every approval request into one single-use token, and gives
each Pi extension dialog a [token of its own](#dialogs-pi). It implies `codex`, `acp`,
`claude` and `pi`, and only composes those four
[native adapters](rpc-and-native-adapters.md); its one dependency of its own is
`getrandom`, for the UUID of each Claude message. **Their semantics, limits and evidence stay
theirs.** Runnable example: [`examples/session_prompt.rs`](../examples/session_prompt.rs).

```toml
agent-link = { version = "0.4", features = ["session"] }
# agent-link = { version = "0.4", features = ["session", "tokio"] } # to await it
```

**Prev:** [Permissions & Probes](permissions-and-probes.md) · **Next:** [RPC & Native Adapters](rpc-and-native-adapters.md)

---

## Choosing a Layer

| Need | Use |
| --- | --- |
| One code path for Codex, Claude, Pi and ACP agents: start, readiness, turns, interrupts, approvals, dialogs and resume | `session::Session` (this chapter) |
| Something the facade doesn't cover, such as model and mode settings, Codex steering or model lists, or Claude's strict resume check | The adapter: [`Session::native`](#the-escape-hatch-sessionnative) for a running session, or the adapter on its own ([RPC & Native Adapters](rpc-and-native-adapters.md)) |
| A CLI or protocol without a native adapter | [`rpc::RpcChild`](rpc-and-native-adapters.md#generic-json-lines-rpc-rpc), with the protocol implemented by the host |
| The CLI's own interactive TUI, with startup dialogs and on-screen delivery checks | [`agent::AgentTerminal`](agents-and-delivery.md) on a PTY |

A session is structured stdio: there's no screen, and every message and event is the
protocol's own. A PTY runs the CLI's TUI, which a person can also use. The two are separate
processes and share nothing.

---

## Starting a Session

### From a profile

```rust
use std::time::{Duration, Instant};
use agent_link::agent::ProfileRegistry;
use agent_link::session::{Session, SessionSpec};

let profile = ProfileRegistry::builtin().get("opencode").expect("built-in");
let spec = SessionSpec::from_profile(profile, "/absolute/path/to/project")
    .with_client("my-app", "1.0.0");
let (session, mut events) = Session::spawn(spec)?;
let info = session.ready().wait_until(Instant::now() + Duration::from_secs(90));
```

The profile declares the protocol that its stdio launch speaks
(`AgentProfile::rpc_protocol`), and the session picks the adapter from it:

| Built-in profile | Protocol (`RpcProtocol`) | What starts | Adapter |
| --- | --- | --- | --- |
| `codex` | `CodexAppServer` | The profile's `codex app-server` launch | `codex::CodexAppServer` |
| `claude` | `ClaudeStreamJson` | The adapter's own launch, `claude::launch_with_options`, with `--permission-prompt-tool stdio`; not the profile's `--print` launch | `claude::ClaudeSession` |
| `opencode` | `Acp` | The profile's `opencode acp` launch | `acp::AcpClient` |
| `antigravity` | `Acp` | The profile's `agy acp` launch | `acp::AcpClient` |
| `pi` | `PiRpc` | The adapter's own launch, `pi::launch_with_options` (`pi --mode rpc`), which never adds `--continue` | `pi::PiSession` |
| `cursor` | None | Nothing: `Session::spawn` returns `SessionError::Unsupported` | None |

- **Defaults:** `RpcLaunchOptions::default()`, so [unattended (YOLO) permissions](permissions-and-probes.md#permission-defaults-permissions).
  The child inherits the host's environment and runs through the user's login shell on
  Unix, as `RpcSpawnSpec::new` does. To change that, use a [prepared spawn](#from-a-prepared-spawn).
- **`with_launch_options`** takes the permissions, program, model and extra arguments, with
  the [same rules as other RPC launches](rpc-and-native-adapters.md#choosing-the-program-model-and-extra-arguments).
  Their `resume` and `probe` must stay `false`: use [`with_resume`](#resume) instead.
- **The folder:** ACP sends it to the agent as the session's folder, so for ACP it must be
  absolute and valid UTF-8. Otherwise `spawn` refuses it before anything starts.
- **The Claude and Pi launches are chosen by ID.** `profile_launch` uses the adapter's
  launch for any profile whose ID is `claude` or `pi`, including one that a host registers
  in place of the built-in. A host profile with another ID that declares
  `ClaudeStreamJson` gets its own `rpc_launch_with_options`, which must start a persistent
  stream-json session; one that declares `PiRpc` gets its own launch too, which must not
  choose a session.
- **Host profiles** declare a protocol by implementing `rpc_protocol`. Declare one only if
  the launch speaks that protocol on stdio as soon as it starts. See
  [Adding an Agent](adding-an-agent.md#native-protocol).

`spec.protocol()` returns the protocol, or `None` for a profile that declares none.
`SessionSpec`'s `Debug` shows no argument, environment value, resume ID or client identity.

### From a prepared spawn

Use a prepared spawn for a custom environment, shell,
[final environment step](permissions-and-probes.md#keeping-the-final-environment-final_env),
trace setting or [tool attachment](application-tools.md). `profile_launch` builds exactly
the launch that `from_profile` would start, and its protocol, without starting anything:

```rust
use agent_link::agent::RpcLaunchOptions;
use agent_link::rpc::RpcSpawnSpec;
use agent_link::session::{SessionSpec, profile_launch};

let (launch, protocol) = profile_launch(profile.as_ref(), &RpcLaunchOptions::default())?;
let mut spawn = RpcSpawnSpec::new(launch, project_dir);
spawn.env.inherit = false; // then set what the agent needs
let spec = SessionSpec::from_spawn(spawn, protocol);
```

- `from_spawn` takes an `RpcSpawnSpec` or an `RpcSpawn` (for a `FinalEnv`).
- **Nothing about the launch is checked against the protocol.** A launch that doesn't speak
  it fails the handshake.
- **Launch options are refused** with a prepared spawn: build them into the launch.
- **Claude:** the launch must not resume or continue a session itself; use `with_resume`.
  Without `--permission-prompt-tool stdio`, Claude sends no approval requests.
- **Pi:** the launch must not choose a session (`--continue`, `-c`, `--resume`, `-r`,
  `--session`, `--session-id` or `--fork`), and with `with_resume` it must not have
  `--no-session` or `--`. `spawn` refuses those before anything starts.
- **Tools:** attach them to the launch that `profile_launch` returns. For `claude`,
  `AgentTools::rpc_launch` would build the profile's `--print` launch instead. Tool
  attachments haven't been run through the facade.

### Options

| Method | Default | Effect |
| --- | --- | --- |
| `with_launch_options(options)` | `RpcLaunchOptions::default()` | The profile's launch options. Only with `from_profile` |
| `with_resume(id)` | A new session | Restores exactly this native session. See [Resume](#resume) |
| `with_client(name, version)` | `agent-link` and this crate's version | The identity in Codex's and ACP's `initialize`. Claude and Pi have no such field. Neither may be empty |
| `with_startup_timeout(timeout)` | 60 seconds | How long the whole handshake may take, from spawn. Zero is refused |
| `with_turn_timeout(timeout)` | One hour | How long an ACP turn may take, from `send`, and how long Pi may take to answer an abort, from `interrupt`. Zero is refused. Codex, Claude and Pi turns aren't bounded by it: see [What `send`'s deadline bounds](#what-sends-deadline-bounds) |
| `with_approvals(policy)` | `ApprovalPolicy::Surface` | See [Approvals](#approvals) |
| `with_native_events(native_events)` | `NativeEvents::Retain` | Whether events keep the native envelope. Approval tokens keep their request either way |
| `with_codex_limits`, `with_acp_limits`, `with_claude_limits`, `with_pi_limits` | Each adapter's defaults | See [Limits](#limits). Pi's include how long a [dialog](#dialogs-pi) waits for an answer |

### What `spawn` refuses

`Session::spawn(spec)` returns `(Session, SessionEvents)` without waiting for the agent.
**Nothing has started** when it returns one of these:

- `SessionError::Unsupported` for a profile that declares no protocol, such as `cursor`.
- `SessionError::Transport` for launch options that the profile refuses, launch options
  with a prepared spawn, `resume` or `probe` in the launch options, an empty resume ID, a
  zero startup or turn timeout, an empty client name or version, an ACP folder that isn't
  absolute UTF-8, invalid adapter limits, a Pi launch that chooses a session, a Pi resume
  ID that [Pi wouldn't read as one](#resume), and spawn failures.

On Unix, a program that doesn't exist usually still passes `spawn`, because the login shell
starts. Readiness then fails.

---

## Lifecycle and Readiness

A short-lived helper thread sends the handshake. It waits only on request tickets, so it
finishes whether or not events are read, and reading events never waits for it. It exits
once readiness is settled, or as soon as the session closes.

| Protocol | New session | `with_resume(id)` |
| --- | --- | --- |
| Codex | `initialize`, then `thread/start` | `initialize`, then `thread/resume` |
| ACP | `initialize`, then `session/new` | `initialize`, then `session/resume` or `session/load` ([which](#acp-resume-or-load)) |
| Claude | `initialize` | `--resume=<id>` on the launch, then `initialize` |
| Pi | `get_state`, whose response binds the session's ID | `--session <id>` last on the launch, then `get_state`, which must report exactly `<id>` |

`session.ready()` returns a `ReadyTicket`, and clones observe the same outcome.
`outcome()` returns it without waiting, if the handshake has finished. `wait_until(deadline)`
blocks; `None` there is a timeout, which cancels nothing, because the startup timeout still
applies. The outcome is:

- `Ok(SessionInfo { protocol, session_id })`. `session_id` is the native ID for a later
  resume: the Codex thread, the ACP session, the Claude session or the Pi session. **A new
  Claude session reports its ID with its first turn, so it's `None` here.** Read
  `session.session_id()` after that turn. Pi reports its ID at once, but saves the
  session's file only with its first message, so a Pi session without a turn can't be
  resumed.
- `Err(SessionFailure)`: why the handshake failed, such as `Rejected` when the agent
  answered a handshake request with an error, `DeadlineExceeded` after the startup timeout,
  or `Closed` after `close()`. The session has ended, and its event stream closes.

**Events queue during the handshake, within the adapter's event budget.** ACP publishes
the handshake's responses as events, and an ACP `session/load` replays history before its
response. If that history holds more events than the budget, the connection ends with
`SessionFailure::ConsumerLagged`. If a resume may load, read events while you wait for
readiness, for example by checking `ready().outcome()` between short `recv_until` calls.

`session.session_id()` returns the native ID once the handshake has succeeded: the resumed
ID, or the one that the agent reported. It's still readable after a later failure, and
`None` if the handshake failed. `session.generation()` is the adapter's local transport
generation, never a native ID.

### Closing

`session.close()` settles readiness with `SessionFailure::Closed` if the handshake hasn't
finished, settles the adapter's tickets and tears the child down asynchronously. The event
stream closes after its queued events. It's idempotent, and dropping the `Session` does the
same. Every call returns with the adapter's tickets settled, also one that races another
close or the adapter's own failure. **It cancels no remote work explicitly:** call `interrupt` first if the agent should
stop a turn. Event receivers never keep the session alive.

### Threads and locks

`Session` and `SessionEvents` are `Send + Sync` and need no async runtime. Each adapter
keeps its dispatcher thread, and the facade adds only the helper thread above. The facade's
own lock is taken before an adapter's, never during blocking I/O, a wait or a host
callback, and adapters never take it. A task's waker counts as a host callback: an
approval answer that ends the connection, such as an expired Codex one, settles the
tickets and closes the event stream only after the facade's lock is released, so a waker
may call back into the session. Events are mapped as they are received, so their
order and bounds are the adapter's.

**A request budget of one is enough for the facade's own requests.** An adapter keeps a
request charged until its dispatcher has released it, shortly after the request's ticket
settles. The handshake's second request (Codex `thread/start` or `thread/resume`, ACP
`session/new`, `session/resume` or `session/load`) and the identity check after a
[handled Pi prompt](#when-a-turn-ends), or one without a known disposition, wait for a slot within their deadline instead of
failing. The Pi check never waits in your receive: if it finds the budget full, a second
short-lived thread waits for the slot. `send` itself never waits: with a full budget it
returns `Transport(Error::QueueFull)`, and you can send again.

---

## Turns

`session.send(text, deadline)` starts one turn. **It never queues.** Nothing is sent when it
returns one of these:

| Error | When |
| --- | --- |
| `SessionError::NotReady` | Before the handshake has succeeded |
| `SessionError::Busy` | Until the previous turn's end has been received, or while a resumed Codex thread is still active |
| `SessionError::Closed(failure)` | After the session has ended |
| `SessionError::Transport(..)` | Empty or oversized text, an expired deadline, or a full queue |

ACP checks the caller's deadline when it admits the prompt. Its separate turn timeout
bounds the wait for the response that ends the turn.

Each admitted send ends in **exactly one event with `turn_end` set**, or the event stream
closes with `session.failure()` set. Nothing is resent. **A turn ends only when your reader
receives that event**, so `send` stays `Busy` until then.

### When a turn ends

| Protocol | The event with `turn_end` | `status` | `rejected` |
| --- | --- | --- | --- |
| Codex | The root `turn/completed` for the turn that the `turn/start` response named. If that response is a native error, or the turn had already ended when it arrived, the `turn/start` response itself (`native_method` `"turn/start"`, kind `Other`) | Codex's turn status: `completed`, `interrupted` and `failed` map to `Completed`, `Interrupted` and `Failed`, anything else to `Unknown`. A response that ends a turn whose status the adapter didn't record gives `Unknown` | `true` for an error response to `turn/start` |
| ACP | The `session/prompt` response | `end_turn` is `Completed`, `cancelled` is `Interrupted`, any other stop reason is `Unknown`. An error response is `Failed` | `true` for an error response that arrives before any update or request from the agent in that turn. An error after one is a failed turn, not a refusal |
| Claude | The first `result` after the send that names the message's UUID, or that names no message at all | `success` with `is_error: false` is `Completed`; `error_during_execution`, `error_max_turns`, `error_max_budget_usd` and `error_max_structured_output_retries` are `Failed`; anything else is `Unknown` | Never: Claude's refusals arrive as an error result |
| Pi | The `agent_settled` that ends the run that the `prompt` started (its response's disposition `started`). A prompt that started no run ends at its response (`native_method` `"response"`, kind `Other`) | `aborted: true` is `Interrupted`; otherwise Pi's own rule, the run's last assistant stop reason: `stop`, `length` and `toolUse` (a run that ends on a terminating tool call) are `Completed`, `error` is `Failed`, `aborted` is `Interrupted`, anything else `Unknown`. A prompt without a run: `Completed` for disposition `handled` (an extension consumed it), or `Failed` if Pi reported that the extension command's handler failed (`Unknown` if that report can also be for a prompt that was sent beside the turn's through the native adapter), at the response to a `get_state` that the facade then sends, because an extension command can switch sessions: another identity ends the session with `SessionFailure::Protocol` instead of the turn; `Unknown` for `queued` or a disposition the adapter doesn't know; `Failed` for a `success: false` response | Never: a `success: false` response means that no run started, not that nothing happened |

**Use `turn_end`, not `EventKind::TurnCompleted`:**

- The Codex `turn/start` response that ends a turn has kind `Other`, and so does an ACP
  error response.
- When Codex ends a turn before answering `turn/start`, its root `turn/completed` arrives
  first, without `turn_end`. The response carries it.
- A Codex subagent's `turn/completed` has [`Scope::Other`](#scope) and never ends the root
  turn, even when it reuses the root turn's ID.
- **Claude's `result` ends the turn of the user messages that it names.** The facade gives
  each message a random UUID. Claude lists the messages that a turn consumed in its result
  (`user_message_uuids`, and `user_message_uuid`), so a result that names user messages
  ends the turn only if the message's UUID is among them. A result that names others, or
  has an empty list, is another turn's and ends nothing: for example a turn that was
  already running when Claude read the message, or one that an interrupt stopped after it
  put the message back for a later turn. The adapter checks the UUID directly against the parsed list,
  including entries beyond the first 64.
- **A Claude `result` that names no message ends the turn by its place in the stream.**
  Older Claude versions name none, and Claude Code 2.1.337 names none in the result of a
  turn that no client message started, such as a background task's. The facade takes the
  first such result after the send. **A `result` that Claude sent before the `send` never
  ends it**, even if you read it only afterwards, such as the result of a background task
  that arrived while the session was idle. The same holds for a result that Claude sent
  while the message still waited to be written. If the transport reports the message was
  never written, every buffered result is excluded. The transport records how many of Claude's
  lines it had read when its writer took the message, so the Claude adapter notes the
  last result among them even if it comes to it only after the write; the facade takes
  only a later one. A result without names that Claude had sent but the transport hadn't
  read yet at that moment can't be told apart, and neither can one that Claude sends
  after it read the message.
- **Pi's `agent_end` isn't the end.** Pi can retry or continue in the same run after it
  (`willRetry`), and a later `agent_start` in that run isn't a new turn. Only
  `agent_settled` ends the run.
- **A Pi prompt that starts no run ends at its response, or at its identity check.**
  `queued` means Pi queued it into a run that this turn didn't start, so the facade doesn't
  wait for a run that may never come, and doesn't report it as `Completed`. A `handled`
  response, and one without a disposition that the adapter knows, end the turn once the
  identity check below has succeeded; the latter as `Unknown`. A run that an extension starts after
  `handled` arrives outside any turn; Pi refuses a `send` while it runs, which ends that
  turn as `Failed`, and `interrupt` never aborts that run.
- **Until a handled Pi prompt's identity check succeeds, nothing is the root's reply.** An
  extension command can switch sessions and write text before Pi answers its prompt as
  `handled`. So from the prompt's write until its response, and after a `handled`
  response until the facade's `get_state` shows the same session, events name no session
  (`portable.context.session_id` is `None`) and [`reply()`](#reply-text) is `None`. A
  response without a disposition that the adapter knows (missing, or a value it doesn't
  know) gets the same check: nothing shows that no command ran.
  **Don't save their text to this session's conversation.** If the session changed, the
  stream then closes with `SessionFailure::Protocol`. A prompt that starts a run is
  answered before the run's first record, so an ordinary turn loses nothing.
- **A Pi refusal is never `rejected`.** Pi 1.8.0 runs extensions' input handlers before it
  checks the model, its credentials and the active run. A handler can ask a question or
  act, and Pi can refuse the prompt afterwards with `success: false`. No run started, but
  something may have happened, so the turn ends as `Failed` with `rejected: false`: don't
  send it again as if nothing had happened.
- **A Pi run can end on a tool call.** When every result of a run's last tool batch says
  `terminate`, such as a final structured-output tool's, Pi skips the follow-up response,
  and the last assistant stop reason is `toolUse`. That turn is `Completed`.
- **An ACP agent's own request never ends a turn.** The two directions number their
  requests separately, so an agent's request can carry the method and ID of the
  outstanding `session/prompt`. The adapter marks responses, and the facade ends the turn
  only at one.
- **A handled Pi prompt can be a failed extension command.** Pi 1.8.0 answers a prompt
  whose command handler threw as `handled`, after an `extension_error` record for
  `command`. The turn then ends as `Failed`, not `Completed`. `Completed` means only that
  Pi reported no failure of the command.
- **`rejected` means that the turn never started, so an ACP error counts only before the
  agent's own messages.** ACP's `session/prompt` stays open for the whole turn: an agent
  can stream text or run an approved tool and then answer with an error. That turn ends as
  `Failed` with `rejected: false`, so don't send it again as if nothing had happened. ACP
  has no stronger proof of a refusal than that silence: an agent that works without
  reporting anything and then answers with an error looks the same as one that refused.
  The ACP adapter records that silence as it reads the agent's records, from the moment it
  hands the prompt to the writer until the response. **It doesn't depend on when you read
  events:** an update that the agent sent while idle is never the next turn's, even if you
  read it after `send`, or the adapter itself comes to it only after it has handed over
  the prompt: the transport had read it before its writer took the prompt.

Codex `turn/start` responses that end nothing are hidden, as the Codex adapter hides every
response.

### What `send`'s deadline bounds

`send`'s deadline bounds **only the agent's acknowledgement of the turn, never the turn
itself**, so the same short deadline suits every protocol, except for a Pi session whose
[dialogs](#dialogs-pi) a person answers (below). A deadline that has already passed is
refused with `SessionError::Transport`, and nothing is sent. **Missing it afterwards ends
the connection** with `SessionFailure::DeadlineExceeded`, and whether the agent acted on
the message is unknown.

| Protocol | The deadline bounds | What bounds the turn |
| --- | --- | --- |
| Codex | The `turn/start` response | Nothing. Use `interrupt` or `close` |
| ACP | Nothing once admitted: ACP has no acknowledgement before the `session/prompt` response, which ends the turn | The turn timeout: `SessionSpec::with_turn_timeout`, **one hour** by default, from `send`, for the request's write and its response. Missing it ends the connection with `DeadlineExceeded` |
| Claude | Writing the message, and for a resumed session Claude's report of its ID | Nothing. Use `interrupt` or `close` |
| Pi | The `prompt` request's write and response, which says whether a run started, and any dialog that an extension opens before that response | Nothing. Use `interrupt` or `close` |

The turn timeout must not be zero, or `spawn` refuses the spec. It bounds ACP turns,
because the adapter needs the `session/prompt` response's deadline when the request is
sent, and [Pi aborts](#interrupting); Codex, Claude and Pi turns aren't bounded, because the
facade has no timer thread to end them. Keep your own deadline for reading events, as the
example does, and call `interrupt` or `close` when a turn takes too long.

**A Pi dialog can hold up the acknowledgement.** An extension's input handler or command
can open a dialog before Pi answers `prompt`, and Pi answers only once the dialog is
resolved. If `send`'s deadline passes first, the session ends with `DeadlineExceeded`,
although the dialog's own deadline is later (5 minutes by default), and its token becomes
stale. So when a person answers dialogs (`ApprovalPolicy::Surface`), give `send` a
deadline that leaves time for that person's answer, such as the dialog timeout
(`pi::Limits::dialog_timeout`). A short deadline is enough under the automatic policies,
which cancel each dialog at once, and for a host that cancels or answers dialogs itself
without asking anyone, as the example does.

### Interrupting

`session.interrupt(deadline)` asks the agent to stop the current turn: Codex
`turn/interrupt` for the observed active turn, ACP `session/cancel` (which also cancels its
pending permissions), Claude's `interrupt` control request and Pi's `abort`. The turn still
ends with its own event, and **its `TurnEnd::interrupt_requested` is set on every
protocol** once an interrupt was admitted during the turn. The status stays the agent's
own: usually `Interrupted` for Codex (its `interrupted` status), ACP (its `cancelled` stop
reason) and Pi (`agent_settled` with `aborted: true`).
**Claude has no interrupted status:** its interrupted turn ends with an error result,
`Failed` for a known error subtype such as `error_during_execution`, or `Unknown` for a
result subtype that the adapter doesn't know. A turn can also complete or genuinely fail
before the interrupt takes effect, and Claude's result doesn't say which, so the facade
never relabels it as `Interrupted`.

The deadline bounds Codex's `turn/interrupt` response, Claude's control response and the
ACP write (`session/cancel` is a notification), and missing it ends the connection.
ACP accepts a cancel or permission reply flushed before its deadline even when its
dispatcher observes the receipt later. If the prompt ends while its cancel is queued,
the next prompt enters the transport after that cancel.

**Pi answers an abort only once its run has settled**, which can take as long as the run
needs to stop. A short deadline there would end a session whose run is stopping normally,
so Pi checks the caller’s deadline at admission.
**The turn timeout, from the call, bounds the abort's write and response instead**; missing
it ends the connection with `SessionFailure::DeadlineExceeded`. Another `interrupt` sends
another abort, each answered once the run has settled.

- `SessionError::NoActiveTurn` if there's no turn to interrupt, or not yet: Codex needs the
  ID in the response to the facade's own `turn/start`, and that ID must still be active.
  This check also applies while the turn's completion is waiting in the event queue.
  A resumed Codex thread that was already active can be interrupted using its observed ID.
  A resumed Claude session needs Claude to have reported its ID, and a Pi turn needs the
  run that its prompt started to be active: Pi's `started` response to that prompt, then the run's
  `agent_start`. Before that, Pi would answer an abort at once, and the run would start
  anyway. **Pi's abort names no run**, so the facade never sends one while the active run
  isn't this turn's, such as a run that an extension started: that prompt is refused, and
  an abort would stop the extension's run instead. The facade sends the abort with the Pi
  adapter's `abort_run`, which checks the run together with the admission and withdraws
  the abort in the same step that records the run's end, also while it waits behind
  another write. If the turn's run ends before the transport's writer takes the abort,
  nothing is written.
  **Once the abort is being written, Pi stops whichever run is active when it reads it.** If
  the turn's run settles and an extension starts another in that time, that run is
  aborted, and nothing sent to Pi can prevent it. An ACP or Claude turn needs its prompt
  to be written to the agent first, because
  those adapters write a cancel or control request ahead of queued messages: right after
  `send`, retry `interrupt` until it's admitted.
  **Claude's interrupt names no turn either.** Once the Claude adapter has read the
  turn's result, the turn has nothing left to interrupt, even if you haven't received the
  event that ends it yet: an interrupt then would stop a later turn, such as a background
  task's. The adapter records that result as it reads it, under the lock that admits the
  interrupt. An interrupt admitted before then is written, and Claude stops whichever
  turn is active when it reads it. It is written before any message that you send
  afterwards, so it never stops the next `send`'s turn.
- `SessionError::Busy` while a Codex interrupt is pending. Otherwise, as for `send`.

---

## Events

`SessionEvents` is the session's single event consumer, in arrival order. Receiving takes
`&mut self`, so only one thread or task receives at a time: events change the turn state
in the order they're received.
`events.recv_until(deadline)` returns the next event, or `None` for a timeout or the end of
the stream. `session.failure()` tells those apart. An event already in the queue can be
returned after the deadline. For a turn-wide timeout, check the clock before handling
each event, as the `session_prompt` example does.

| Field | Meaning |
| --- | --- |
| `portable` | The adapter's [`portable::EventV1`](rpc-and-native-adapters.md#portable-event-projection-portable), unchanged. Its context has the native session, turn, item and request IDs |
| `native` | The complete native envelope, unless `NativeEvents::Omit` |
| `approval` | A single-use [`SessionApproval`](#approvals) for an approval request on the root session |
| `auto_answer` | What an automatic [`ApprovalPolicy`](#policies) answered, if one did |
| `dialog` | A single-use [`SessionDialog`](#dialogs-pi) for a question from a Pi extension. Never an approval |
| `auto_cancel` | The cancellation that an automatic policy sent for the event's dialog, if one did |
| `scope` | [`Root` or `Other`](#scope) |
| `replayed` | [Replayed ACP history](#replayed-history), not new activity |
| `turn_end` | Set on exactly the event that [ends the turn](#when-a-turn-ends) |

Events can hold prompts, output, commands and paths, so their `Debug` shows only the
facade's facts: the sequence number, which fields are present, the scope, replay and turn
end.

**Read events promptly.** The adapter's event budget bounds what waits here, and a full
queue ends the connection with `SessionFailure::ConsumerLagged`, or
`SessionFailure::Overloaded` for Claude. Dropping the receiver makes the next event end the
connection the same way. It never keeps the session alive or delays its teardown.

### Reply text

`event.reply()` gives the reply text that an event adds, the same way on every protocol:
**append `reply.text` from every event that has one, and each reply item's text arrives
exactly once**, streamed wherever the protocol streams it. It works the same through
`recv_until`, `recv` and `poll_recv`.

```rust
if let Some(reply) = event.reply() {
    if reply.rewrite || last_item.is_some_and(|item| item != reply.item) {
        println!(); // a new item, or a rewritten one, on its own line
    }
    last_item = Some(reply.item);
    print!("{}", reply.text);
}
```

| `ReplyText` field | Meaning |
| --- | --- |
| `text` | The new part: a borrowed slice of the event's own text. Never empty, unless a rewrite empties the item |
| `item` | A `ReplyItem`, the facade's identity for one reply item, unique within the session. Start a new line or block when it changes. It names no native item: those stay in `portable.context` |
| `phase` | The item's native `TextPhase`: Codex's `commentary` or `final_answer`, from this event or an earlier snapshot of the item. `Unknown` for ACP, Claude and Pi |
| `rewrite` | A snapshot that doesn't extend what the item has delivered. `text` is then the item's whole new text, to show in place of the old. A host that appends it anyway loses nothing |

`portable` keeps each protocol's own updates unchanged; the facade reconciles them:

| Protocol | Native text (`portable`) | What `reply()` gives |
| --- | --- | --- |
| Codex | `Delta` for each `item/agentMessage/delta`, and `Replace` snapshots of the same item on `item/started` and `item/completed` | Each delta, and only the part of a snapshot that its item hasn't delivered |
| ACP | `Delta` for each `agent_message_chunk`, without an item ID | Each delta. A new item starts after a root event that names a tool call (an item ID) |
| Claude | `Replace` for each whole `assistant` message, one per content block, with the message ID as its item. Partial `Delta`s before it only if the launch has `--include-partial-messages` | Each block whole, as its own item. With partial messages: each delta, then only the part of the whole block that its deltas didn't deliver |
| Pi | `Delta` for each `text_delta`, then `Replace` with the block's whole text on `text_end`, with the adapter's item `"<message>:<contentIndex>"` | Each delta, and only the part of the whole block that its deltas didn't deliver. Each text block is its own item |

`reply()` is `None` for an event without new reply text, for another thread's text
([`Scope::Other`](#scope)) and for [replayed history](#replayed-history): read those from
`portable`. Text with only an approval, a tool call or a turn end has none either.

**Pi text whose session isn't confirmed has none.** While a prompt is unanswered, and
after a prompt that an extension handled until the [identity check](#when-a-turn-ends)
succeeds, Pi's text can be another session's, so the event names no session and `reply()`
is `None`. Text of this session's that arrived in that time isn't given again as it was.
If one of its blocks goes on after the check, `reply()` gives the block's later deltas
and then, with Pi's `text_end`, its whole text as a `rewrite`.

**Claude's partial messages.** `profile_launch`'s Claude launch doesn't ask for them, so
Claude's text arrives a content block at a time. The adapter maps partial `text_delta`
events, but that is covered only by a synthetic unit test; no recorded fixture or live
check shows how Claude orders them against its whole messages. A [prepared
spawn](#from-a-prepared-spawn) can add `--include-partial-messages`, and `reply()` handles
it: the deltas that come before a whole text block are matched against that block. If
Claude sent the deltas of several text blocks before the first whole block, that block
would be a rewrite, so a host that replaces on `rewrite` still shows the right text.

**Memory.** The facade keeps no reply text. It tracks at most `session::REPLY_ITEMS` (64)
items, each a fixed 48-byte record (on 64-bit targets) of digests and lengths, and clears
them at each turn end. Past the cap, the item updated least recently is dropped; if the
agent changes it again in the same turn, that text arrives as a new item's, and a
snapshot whole again. Each event's text is digested once, in the receive that returns it.

### Scope

An event has `Scope::Other` only when it names a native session that differs from the
session's own. It never ends the root turn and never carries a usable approval token. An
event that names no session is `Root`.

**Before the root's identity is known, a named event is `Root` without reply text.** A new
Codex thread or ACP session gets its ID from the handshake's last response. An event that
names a session and is read before that can be another thread's, so `reply()` is `None` for
it: read its text from `portable`. The same event read after the handshake can be `Other`.
A resumed session's root is the ID that you asked for, so its events' scope is known from
the start.

- **Codex:** subagent threads share the connection, and their events are `Other`. The
  adapter refuses their approval requests with `-32601`.
- **Claude:** never `Other`. Its adapter ends the session with `SessionFailure::Protocol`
  for any other session ID.
- **Pi:** never `Other`. A Pi process has one session at a time, and its records name no
  other. An extension command can switch it, so an event that the adapter can't vouch for
  names no session: it's `Root`, [without reply text](#reply-text).
- **ACP:** a `session/update` for another session ends the connection with
  `SessionFailure::Protocol`, and the adapter refuses a permission request for another
  session without a token. **OpenCode's subagent updates and requests carry the main
  session's ID, so they're `Root`.** Tell them apart by their
  [`_meta["opencode/child-session"]` mark](rpc-and-native-adapters.md#opencode) in the
  native envelope.

### Replayed history

`replayed` is set on ACP `session/update` events that arrive while a `session/load` is
waiting for its response: the old conversation, not new activity. It's never set for Codex,
Claude or Pi. A resumed Pi session's history isn't sent as events: the adapter never asks
Pi for it. A Codex resume's turn history is in the `thread/resume` response, which the
facade doesn't publish; read it from the adapter's `snapshot().thread` through
[`Session::native`](#the-escape-hatch-sessionnative). Approval requests that Codex repeats
for a resumed thread's active turn aren't marked as replayed either.

---

## Approvals

An approval request on the root session carries a `SessionApproval` in `event.approval`.
Its `allow()` and `deny()` choose the matching one-time native decision. Pi has no
approvals: its extensions' questions are [dialogs](#dialogs-pi).

| Protocol | `allow()` | `deny()` |
| --- | --- | --- |
| Codex | `"accept"` | `"decline"`, else `"cancel"` |
| ACP | The first option of kind `allow_once` whose ID no other option has | The first such option of kind `reject_once`, else the native `cancelled` outcome |
| Claude | Allow, with the request's own tool input | Deny, with the adapter's denial message |

- **No session-wide or persistent choice is ever made:** never Codex's `acceptForSession`
  or an amendment, and never an ACP `*_always` option. ACP options are chosen by their
  `kind`, never by ID, name or position.
- **A decision that isn't offered** returns `SessionError::DecisionNotOffered` without
  using the token, which stays valid. That happens for a Codex request without `"accept"`
  (allow) or without both `"decline"` and `"cancel"` (deny), an ACP request without an
  `allow_once` option (allow), or whose every `allow_once` option shares its `optionId`
  with another option (the reply carries only the ID, so it could mean a persistent
  grant; the first option of the kind whose ID is its own is chosen, and a deny without
  one sends the native `cancelled` outcome), and a Claude request without a tool input
  object (allow).
  `offers(decision)` checks first. It reads only the request, so a stale token can still say
  yes.
- **Single use:** clones share one native claim, so once a reply is admitted, every clone
  returns `SessionError::StaleApproval`. So do tokens for an ended session, for a request
  whose turn has ended (on every protocol, from the receive that returns the turn's end),
  for one that the agent cancelled, and for an expired one. An
  expired Codex token also ends its connection, as the Codex adapter does. An answer on
  another thread than the reader's is admitted before that receive or refused as stale,
  never after it.
- **Answer a request before its turn ends.** One that its turn left unanswered is still
  pending in the adapter: unless the agent withdraws it, it expires and ends the connection
  like any unanswered request. Only the native token (`approval.native()`) can still
  answer it, because the adapters don't check the turn.
- **Dropping a token sends nothing.** The request stays pending until it expires.
- **A full reply queue depends on the protocol.** ACP and Claude return
  `Transport(Error::QueueFull)` and leave the token usable, so you can answer again once
  earlier replies are written. **Codex can't retry:** its adapter uses the token up and
  ends the connection with `SessionFailure::Overloaded`, so the answer returns
  `SessionError::Closed(SessionFailure::Overloaded)` and the request is lost with the
  session. Codex's replies share `CodexLimits::control_capacity` (8 by default) and
  `control_bytes` with its interrupts and the adapter's own replies until each is written,
  so set them with `SessionSpec::with_codex_limits` for the answers that you can have
  outstanding at once.
- `request()` returns the native request's parameters: Codex's `params`, ACP's `params`
  and Claude's `request` object (`subtype`, `tool_name`, `input`, …). **They can hold
  commands, paths and file contents, so treat them as sensitive.** `deadline()` is when the
  request expires, measured from its arrival, not from when you read it.

`allow`, `deny` and `answer(decision)` return a `ReplyTicket` without waiting for the pipe.
It observes only the write of the reply, not the tool's execution:

| `ReplyOutcome` | Meaning |
| --- | --- |
| `Written` | Written and flushed to the agent |
| `NotWritten(failure)` | Proven not written, because the session ended or the agent withdrew the request |
| `Unknown(failure)` | Not confirmed: it may have reached the agent. **Never resend it** |

A flushed Claude approval reply keeps its `Written` outcome if the session closes before
the dispatcher publishes the receipt.

`approval.native()` returns the native token for a provider-specific answer. It bypasses
the decision rules above, though not the adapter's own checks.

### Policies

`SessionSpec::with_approvals` chooses what happens to every approval request:

| `ApprovalPolicy` | What happens |
| --- | --- |
| `Surface` (default) | The event carries a usable token for the host to answer |
| `AutoDeny` | The facade denies each request as it delivers its event, and records the reply in `event.auto_answer` |
| `AutoAllow` | The facade allows each request once, and only that request. A request that doesn't offer a one-time allow is denied instead |

Neither automatic policy answers a Pi dialog: both [cancel it](#dialogs-pi).

- **Every policy delivers the request's event**, so the host can audit it. None of them
  widens permission.
- **An automatic policy answers when `recv_until` returns the event**, so it needs a reader
  too: an unread request still expires.
- `auto_answer` holds the decision sent (`Deny` when `AutoAllow` found no one-time allow)
  and the reply's ticket, or why it couldn't be sent. After an error, the request is still
  pending: the event's token can answer it, or it expires. For example, `AutoDeny` can't
  deny a Codex request that offers neither `"decline"` nor `"cancel"`.
- Under an automatic policy, `event.approval` is already used, so answering it again
  returns `StaleApproval`.

### When approval requests arrive

Profile launches default to unattended permissions, so many requests never arrive. To have
the agent ask, set `Permissions::AgentDefault` or `Permissions::Custom` in
`with_launch_options`; see [permission defaults](permissions-and-probes.md#permission-defaults-permissions).
The built-in `claude` launch routes approvals over stdio, but bypass mode or Claude's own
rules can still answer a request before it's sent. OpenCode 2.4.2
[ignores the profile's `OPENCODE_PERMISSION`](rpc-and-native-adapters.md#opencode), so it
can ask even with the default launch.

### Expiry ends the connection

**An unanswered request expires and ends the connection** after the adapter's approval
timeout. Nothing is granted by expiry.

| Protocol | Default timeout | Failure |
| --- | --- | --- |
| Codex | 300 seconds (`CodexLimits::approval_timeout`) | `SessionFailure::ApprovalExpired` |
| ACP | 300 seconds (`AcpLimits::approval_timeout`) | `SessionFailure::ApprovalExpired` |
| Claude | 300 seconds, the facade's default: `claude::Limits::default()` with `approval_timeout` raised from the adapter's 60 seconds | `SessionFailure::DeadlineExceeded`, because its adapter doesn't tell expired approvals apart |

`approval.deadline()` reports the expiry on every protocol. **`with_claude_limits` replaces
the facade's Claude limits whole**, so limits built from `claude::Limits::default()` bring
back the adapter's 60 seconds unless you set `approval_timeout` too:

```rust
let mut limits = agent_link::claude::Limits::default();
limits.events = 256;
limits.approval_timeout = Duration::from_secs(300); // or the adapter's 60 seconds
let spec = spec.with_claude_limits(limits);
```

---

## Dialogs (Pi)

Pi has no approval requests. Its extensions ask the user questions instead
(`extension_ui_request`), and each one that waits for an answer arrives in `event.dialog`
as a `SessionDialog`: **never in `event.approval`, and never answered affirmatively by a
policy.** It has no allow or deny, because its meaning is the extension's: nothing is
inferred from its title or options.

| `kind()` | Answer |
| --- | --- |
| `DialogKind::Select` | `select(option)`, one of `options()` |
| `DialogKind::Confirm` | `confirm(bool)` |
| `DialogKind::Input`, `DialogKind::Editor` | `answer(text)` |
| Any | `cancel()`, which gives the extension its default: nothing, or `false` for a confirm |

- **An answer that doesn't fit** its kind, or an option that isn't offered, returns
  `SessionError::DecisionNotOffered` without using the token.
- **Single use:** clones share one claim, so once an answer is admitted, every clone returns
  `SessionError::StaleApproval`. So do tokens whose deadline has passed and tokens of an
  ended session. A dialog doesn't end with its turn; Pi ignores an answer to a dialog that
  it has already resolved, for example after an abort.
- `title()`, `options()` and `request()` read the native request, which can hold anything
  the extension shows: **treat it as sensitive.** `native()` returns the adapter's
  `pi::Dialog`. The answers return a `ReplyTicket` that observes only the write.
- `deadline()` is the earlier of Pi's own `timeout` and the adapter's `dialog_timeout`
  (`pi::Limits`, 5 minutes by default, set with `with_pi_limits`), measured from the
  dialog's arrival. **The session can end first:** a dialog that an extension opens
  before Pi answers `prompt` holds up that answer, which `send`'s deadline bounds. See
  [What `send`'s deadline bounds](#what-sends-deadline-bounds).

**Unanswered, a dialog doesn't end the session, unlike an approval.** At its deadline, the
adapter writes a cancellation itself (or Pi resolves it after its own `timeout`), and the
run goes on. An expiry cancellation uses the dialog's own slot and byte budget until
written, so it can be queued even when the control queue is full. Dropping a token sends nothing.

Under `ApprovalPolicy::AutoDeny` and `AutoAllow`, the facade **cancels each dialog as it
delivers its event**, and records the cancellation's ticket, or why it couldn't be sent, in
`event.auto_cancel`. It never confirms, selects or types anything: an automatic policy
can't know what an extension's question means, so the only safe answer is the one that
gives the extension its default. It cancels at once rather than letting the dialog expire,
because an unattended session would otherwise stall its run for up to 5 minutes per
question. After a full reply queue (`Transport(Error::QueueFull)`), the dialog is still
pending, and the adapter cancels it at its deadline. Under `Surface`, dialogs are the
host's.

---

## Async (`tokio`)

```toml
agent-link = { version = "0.4", features = ["session", "tokio"] }
```

With `tokio` too, an async host awaits the same objects without blocking a runtime thread:

| Blocking | Async |
| --- | --- |
| `ReadyTicket::wait_until(deadline)` | `ReadyTicket::wait_async().await` |
| `ReplyTicket::wait_until(deadline)` | `ReplyTicket::wait_async().await` |
| `SessionEvents::recv_until(deadline)` | `SessionEvents::recv().await`, or `poll_recv(cx)` for a `futures::Stream` wrapper of your own |

```rust
session.ready().wait_async().await?;
session.send("Summarise the README", Instant::now() + Duration::from_secs(30))?;
while let Some(event) = events.recv().await {
    if let Some(reply) = event.reply() {
        print!("{}", reply.text);
    }
    if let Some(approval) = &event.approval {
        approval.deny()?.wait_async().await;
    }
    if let Some(dialog) = &event.dialog {
        dialog.cancel()?.wait_async().await;
    }
    if event.turn_end.is_some() {
        break;
    }
}
```

- **No thread or task is spawned to wait.** The adapters wake the waiting task when a
  ticket settles, an event arrives or the stream closes. (The one thread that a receive
  can start is the [Pi identity check's](#threads-and-locks), and only for a full request
  budget.) Async waits have no deadline of their
  own: wrap them in `tokio::time::timeout` (which needs Tokio's `time` feature in your
  application) and keep the startup timeout for readiness.
- **The same queue and the same rules.** Async receives read the adapter queue that
  `recv_until` reads, so order, event budgets, overflow, turn ends, `reply()`, automatic
  approval answers and dialog cancellations are the same.
- **Cancel-safe.** A receive takes an event only in the poll that returns it, and the
  facade's reply and turn state change only then. Dropping a pending `recv()`, such as a
  `select!` branch that lost or a timeout, loses no event: the next receive gets it.
  Dropping a `wait_async()` cancels nothing.
- `recv` and `poll_recv` take `&mut self`, so there is one consumer. A host that shares the
  receiver uses `recv_until` on a blocking worker instead. Only the latest poll's waker is
  kept, and every `Ready(None)` after the end is final.
- `send`, `interrupt`, approval and dialog answers only admit work, so they're fine on a
  runtime thread. **There's no async close:** `close()` and Drop never block, because the adapters
  kill and reap the child on their own threads.

---

## Errors and Failures

A `SessionError` is a local refusal from a call: nothing was sent, unless noted, and
nothing is retried. A `SessionFailure` is why the session ended. It's sticky:
`session.failure()` keeps returning it, whether or not events were read. The first
terminal reason wins, and the adapter's own comes first. Messages and `Debug` of both hold
no prompt, argument, stderr or provider text; the native reason stays readable through
`Session::native`.

| `SessionError` | Meaning |
| --- | --- |
| `NotReady` | The handshake hasn't succeeded. Wait for `ready()` |
| `Busy` | A turn is active: its end hasn't been received, or a Codex interrupt is pending. Messages are never queued |
| `NoActiveTurn` | There's no turn to interrupt, or not yet |
| `Unsupported` | The profile declares no native protocol, or the session can't do this |
| `Closed(failure)` | The session has ended, for this reason |
| `Transport(error)` | Spawn, launch or input validation failed, or the transport refused the write. `Error::Closed` means that the agent's input closed while its output is still being read; the session fails soon after |
| `StaleApproval` | The approval or dialog was answered, cancelled or expired, or belongs to an ended session |
| `DecisionNotOffered` | The request doesn't offer that decision, or the dialog doesn't take that answer. The token wasn't used |

| `SessionFailure` | Meaning |
| --- | --- |
| `Closed` | The host closed or dropped the session |
| `Eof` | The agent ended its output or exited |
| `Transport(detail)` | The transport failed. The detail is `None` when the adapter didn't keep it: Claude keeps it for read failures, but not for a write that its pipe refused. Never `WriteDeadlineExceeded`, which is `DeadlineExceeded` |
| `WriteFailed` | A write couldn't be admitted to the transport, including a handshake request that the adapter refused |
| `DeadlineExceeded` | A request's deadline passed, or the handshake didn't finish within the startup timeout, on every protocol whether the adapter or the transport's deadline worker noticed first. Whether the agent acted on the request is unknown. Claude's expired approvals end with this too, and so does a Pi abort that isn't answered within the turn timeout |
| `ApprovalExpired` | An approval request wasn't answered in time (Codex and ACP). Nothing was granted |
| `ConsumerLagged` | Events weren't read in time, or their receiver was dropped (Codex, ACP and Pi) |
| `Overloaded` | A finite queue or registry filled. For Claude, this also means unread events; for Pi, too many unanswered dialogs |
| `Protocol` | The agent sent an invalid message or a conflicting identity, such as another session's ID (for Pi, a `get_state` that reports another session) |
| `Rejected` | The agent answered a handshake request with an error: it refused to start or restore the session. No other session was started in its place |
| `ResumeUnsupported` | A resume was asked for, but the ACP agent advertises neither `session/resume` nor `session/load`. Nothing was sent after `initialize` |

After a failure, start a new `Session`, with `with_resume` to continue the conversation.
**Don't resend a message whose turn didn't end:** it may have reached the agent.

---

## Resume

`with_resume(id)` restores exactly the native session `id` instead of starting one.
**Nothing falls back to a new session:** an ID that the agent refuses fails readiness, and
nothing else starts.

| Protocol | How | Notes |
| --- | --- | --- |
| Codex | `thread/resume` | `send` is `Busy` while the resumed thread is still active. A resumed thread keeps its saved model and effort, and Codex 0.172.0 refused to resume a thread that had no turn ([evidence](agent-launch-validation.md#codex-threads)) |
| ACP | `session/resume` if the agent advertises it, else `session/load` if it advertises that | See [below](#acp-resume-or-load). Use the session's own folder: OpenCode's docs require it |
| Claude | `--resume=<id>` on the launch | The ID is checked after the first message can be written. See [below](#claude-the-id-check) |
| Pi | `--session <id>` last on the launch (`pi::Resume::id`), then `get_state`, which must report exactly `<id>` | See [below](#pi-the-exact-id) |

### ACP: resume or load

The facade prefers `session/resume`, because it doesn't replay history. If the agent
advertises only `loadSession`, it uses `session/load`, which replays the old conversation
as `session/update` events with `replayed: true` before its response, so
[read events while you wait](#lifecycle-and-readiness). If the agent advertises neither,
readiness fails with `SessionFailure::ResumeUnsupported` after `initialize`, and nothing
else is sent. A restore that the agent refuses fails with `Rejected`, without trying the
other method.

OpenCode 2.4.2 and Antigravity 1.5.20 advertised both methods in live checks of the
adapter ([OpenCode](agent-launch-validation.md#opencode-sessions),
[Antigravity](agent-launch-validation.md#antigravity-sessions)), so the facade would use
`session/resume` for them. Neither was resumed through the facade.

### Claude: the ID check

The facade checks a resumed Claude session's ID with
[`ResumeCheck::AfterFirstInput`](rpc-and-native-adapters.md#checking-a-resumed-sessions-id-resumecheck),
because some sessions report their ID only with the first turn: Claude 2.1.332 did so in
safe mode ([evidence](agent-launch-validation.md#claude-sessions)). The trade-off:

- **The first message can be written before the ID is confirmed.** If Claude then reports
  another ID, the session fails with `SessionFailure::Protocol`, and the message may
  already have been sent, possibly to the wrong session. **Never resend it.**
- Readiness reports the requested ID as `session_id` before Claude has confirmed it. Only
  `initialize` has succeeded at that point.
- `send`'s deadline also covers the ID check, so allow time for Claude to report its ID,
  not just for the write.
- Until the ID arrives, `interrupt` returns `NoActiveTurn`.

For the strict check, which sends nothing until the expected ID arrives, drive
`claude::ClaudeSession` directly with `ResumeCheck::BeforeInput`.

### Pi: the exact ID

Nothing is sent before the handshake's `get_state` reports exactly the requested ID, so a
Pi resume never writes a message to another session:

- **Only IDs that Pi reads as IDs:** ASCII letters, digits, `.`, `_` and `-`, starting and
  ending with a letter or digit, and not ending in `.jsonl`. `spawn` refuses any other
  before anything starts, because Pi would read it as a file path.
- **Pi opens a session whose ID merely starts with the one given.** The adapter then sees
  another ID, and readiness fails with `SessionFailure::Protocol`. An ID that Pi can't open
  fails readiness too; nothing falls back to a new session.
- Pi looks the ID up in the working folder's project and runs the session in the folder
  recorded in it. A session that Pi finds only in another project makes Pi ask on its
  terminal whether to fork it, which ends the session.
- Pi saves a session's file with its first message, so a session without one can't be
  resumed.

---

## The Escape Hatch: `Session::native`

`session.native()` borrows the adapter, for what the facade doesn't cover: snapshots,
native outcomes, model or mode settings, steering.

```rust
use agent_link::session::NativeSession;

if let NativeSession::Acp(client) = session.native() {
    // The agent's session options, in ACP's own format.
    let model = client.snapshot().config_option("model").cloned();
}
```

**Using it bypasses the facade's state.** A turn started or ended there isn't tracked, so
`send` can be refused or a turn end can be missed. For example, a turn started with
`CodexAppServer::turn_start` never gets a `turn_end`. Closing the adapter ends the session.
See [RPC & Native Adapters](rpc-and-native-adapters.md) for each adapter's own rules, such
as [ACP models and modes](rpc-and-native-adapters.md#acp-models-and-modes).

---

## Limits

The facade adds a startup timeout (60 seconds by default), a turn timeout for ACP turns and
Pi aborts (one hour by default), one turn at a time, no message queue and at most
`REPLY_ITEMS` (64) tracked [reply items](#reply-text) of 48 bytes each. Everything else is
the adapter's budget, set with `with_codex_limits`, `with_acp_limits`, `with_claude_limits`
and `with_pi_limits`:

| Default | Codex (`CodexLimits`) | ACP (`AcpLimits`) | Claude (`claude::Limits`) | Pi (`pi::Limits`) |
| --- | --- | --- | --- | --- |
| Queued events | 64, 32 MiB | 64, 4 MiB | 64, 32 MiB | 256, 64 MiB (one record per streamed text fragment) |
| Largest frame | 8 MiB | 1 MiB | 8 MiB | 16 MiB |
| Pending approvals | 16, 16 MiB | 16, 2 MiB | 8, 16 MiB | None; pending dialogs: 8, 16 MiB |
| Approval timeout | 300 seconds | 300 seconds | 300 seconds (the facade's; the adapter's own default is 60) | None; dialogs are cancelled after 300 seconds (`dialog_timeout`) |
| A full event queue ends the connection with | `ConsumerLagged` | `ConsumerLagged` | `Overloaded` | `ConsumerLagged` |

See each adapter's section in [RPC & Native Adapters](rpc-and-native-adapters.md) for the
rest of its limits.

---

## Known Limitations

- **Only tested against an offline fake agent on macOS.** No real CLI has been run
  through the facade. See [Validation evidence](#validation-evidence).
- One native session per connection and one turn at a time, with no queue. Text prompts
  only.
- `reply()` is reconciled from each protocol's own text, not from one stream: Claude's
  text arrives a content block at a time with the facade's launch, and how Claude orders
  partial deltas against its whole messages hasn't been recorded. See
  [Reply text](#reply-text).
- `Scope::Other` separates only Codex's other threads. OpenCode's subagent output and
  Claude's subagent messages (`parent_tool_use_id`) are `Root`, so their text is part of
  `reply()`.
- A Claude turn ends at the `result` that names its message's UUID. **A result that names
  no message still ends the turn by its place alone**: every result of an older Claude,
  and, with Claude Code 2.1.337, the result of a turn that no client message started. One
  that the library had read before the `send`, or before the message's write began, is
  never taken, but one that Claude sends afterwards, such as a background task's that
  ends just then, still ends the turn. So does one that Claude sent just before the write
  and that was still in the pipe when the write began. How Claude names messages comes
  from the schema in the Claude Code 2.1.337 program, not from a recorded session.
  Claude never reports `Interrupted` (check `interrupt_requested`) and never sets
  `rejected`.
- A resumed Claude session can send its first message before its ID is confirmed.
- A Pi prompt that Pi queues ends its turn at the response, and one that it reports
  without a known disposition at its identity check, both as `Unknown`; its run, if one
  follows, arrives outside any turn. So does a run that an extension starts.
- Pi text that arrives while a prompt is unanswered, or between a handled prompt (or one
  without a known disposition) and its identity check, has no `reply()`, also when the
  session didn't change. The identity check is one `get_state`: a session that an
  extension switches after answering it isn't noticed until the next such prompt. A
  prompt sent through `Session::native` beside the facade's turn extends that time, and
  after a handled one, text has no `reply()` until a `get_state` that you send yourself
  has matched.
- After a Codex, Claude or Pi acknowledgement, nothing bounds a turn; use `interrupt` or
  `close`. An ACP turn ends the connection after the turn timeout, and so does a Pi abort
  that isn't answered within it.
- An unanswered approval ends the whole connection, after 5 minutes by default. An
  unanswered Pi dialog is cancelled instead, and the session goes on.
- `close` and Drop cancel no remote work explicitly.
- The facade sets no model, effort or mode. Use launch options for Codex (new threads only)
  and Claude, and the adapter through `Session::native` for ACP's session options.

---

## Validation Evidence

| What | Evidence | Scope |
| --- | --- | --- |
| The facade | [`tests/session_facade.rs`](../tests/session_facade.rs) runs one test body per scenario against all four protocols, through the built-in `codex`, `opencode`, `claude` and `pi` profiles' own launches, with the fake agent's [session peer](../tests/support/fake_agent/session_peer.rs) as the program. Its reply text tests run Claude with and without `--include-partial-messages` too, with the peer sending each protocol's text shape: several items, a rewrite and more items than the cap. Pi's own tests cover dialogs answered, cancelled, expired and cancelled by the automatic policies, a dialog that holds up the prompt's response past `send`'s deadline, a retry after `agent_end`, prompts that start no run (a failed extension command among them), an abort that outlives a short `interrupt` deadline, an interrupt that leaves an extension's run alone, the identity check with a full request budget, and the exact resume ID. Others cover an ACP error after the agent's own messages, Codex text before the root is known, and a request budget of one. [`tests/session_async.rs`](../tests/session_async.rs) runs the async receives against the same peer. Unit tests in `src/session/tests.rs` and `src/session/reply.rs` cover the decision and failure mappings, the ACP restore choice, the built-ins' protocols, `profile_launch` (including `antigravity` and `pi`), refused specs, `Debug` redaction and the reply reconciliation | Synthetic messages, offline, on macOS only. The peer's Claude partial messages follow the stream-event shape that the adapter maps, not a recording. Its Pi records follow the Pi adapter's [fixtures](../tests/fixtures/pi-rpc/), derived from Pi 1.8.0's shipped documentation and type definitions; no live Pi interoperability has been checked. No real CLI, model or account; Linux and Windows results unverified |
| The example | [`tests/example_behaviors.rs`](../tests/example_behaviors.rs) runs [`examples/session_prompt.rs`](../examples/session_prompt.rs)'s turn against the same peer: each protocol's reply, items on their own lines, a rewrite, a denied approval, a cancelled Pi dialog, refused, failed and unfinished turns, Codex's other threads and snapshots | The same. The example itself makes real API calls, so tests only compile it |
| The built-ins' protocols | `AgentProfile::rpc_protocol` | A declaration, not evidence that an installed CLI speaks the protocol. See [compatibility metadata](permissions-and-probes.md#profile-compatibility-metadata-compatibility) |
| The adapters beneath | [Their own evidence](rpc-and-native-adapters.md#validation-evidence) and the [live adapter checks](agent-launch-validation.md) of Claude's resume order, Codex threads and ACP restore capabilities | These ran on the adapters, not through the facade |
