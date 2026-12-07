# Changelog

Notable changes to `agent-link`, in the [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
format. Versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html); before
1.0 a minor version may break the API.

## [Unreleased]

## [0.5.0] — 2026-12-07

This release also publishes `agent-link-config` 0.2.0, which requires core 0.5.0. Its own
API is unchanged, but it exposes core types, so it moves to a new minor version with core.

### Added

- `session` feature: `session::Session` drives Codex app-server, ACP and Claude
  stream-json through one API, on top of the existing adapters. It reads the protocol from
  the profile, sends the handshake on a short-lived helper thread and reports readiness
  once, with the native session ID. `send` starts one turn and never queues (`NotReady`,
  `Busy`); exactly one event marks that turn's end, including a turn that the agent
  refuses, or the stream closes with a sticky `SessionFailure`. `send`'s deadline bounds
  only the agent's acknowledgement on every protocol, never the turn; an ACP turn is
  bounded by `SessionSpec::with_turn_timeout` (one hour by default, zero refused), and
  Codex and Claude turns end only by themselves, `interrupt` or `close`.
  `TurnEnd::interrupt_requested` says on every protocol that the host interrupted the
  turn, whose status stays the agent's own (Claude's is an error result). Events keep the
  adapters' `portable::EventV1` and native envelope, and say whether they belong to
  another thread (such as a Codex subagent) or replay ACP history. `SessionEvent::reply()`
  gives each root reply item's text exactly once on every protocol, as it streams:
  Codex's deltas reconciled with its snapshots, ACP's deltas, and Claude's whole content
  blocks (with partial deltas, if a prepared launch asks for them), with a `ReplyItem`, the
  native phase and a `rewrite` flag for a snapshot that replaces the item's text. It keeps
  no text, only `session::REPLY_ITEMS` (64) items' lengths and digests per turn.
  Approvals become one single-use token whose `allow` and `deny` choose only one-time
  native decisions, and a spawn-time `ApprovalPolicy` can answer them automatically. They
  expire after 5 minutes by default on every protocol, Claude's too (the facade raises
  the Claude adapter's 60 seconds; `claude::Limits::default()` is unchanged). Resume uses
  an exact native ID: ACP prefers `session/resume`, then `session/load`, and never starts
  a new session. `session::profile_launch` builds the launch without starting anything;
  for a profile with the ID `claude` it's the adapter's own launch, with approvals routed
  over stdio and without partial messages. With `tokio` too,
  `ReadyTicket::wait_async`, `ReplyTicket::wait_async` and `SessionEvents::recv` (and
  `poll_recv`, for a `futures::Stream` wrapper) await readiness, approval replies and
  events without blocking a runtime thread. They add no thread and no buffer: the
  adapters wake the task, so order, event budgets, terminal overflow, turn ends, reply
  text and automatic approval answers stay as they are, and dropping a pending wait loses
  no event. There's no async close, because `close` and Drop never block.
  The `session_prompt` example
  runs one real turn on `codex`, `claude`, `opencode` or `antigravity` through the same
  code, and the new [Unified Sessions](docs/sessions.md) manual page covers each
  protocol's turn end, reply text, approval decisions, resume, async use and limits. The
  facade has been tested only against an offline fake agent on macOS.
- `agent::RpcProtocol` and `AgentProfile::rpc_protocol` (default `None`) declare which
  native protocol a profile's stdio launch speaks: `codex`, `opencode`, `antigravity`,
  `claude` and `pi` do; `cursor` doesn't. Host profiles can declare one too.
- `pi` feature: `pi::PiSession` drives Pi's RPC mode (`pi --mode rpc`) over owned stdio,
  with one dispatcher thread and the same bounded frames, budgets and sticky failure as
  the other adapters. `get_state`, text `prompt` and `abort` return tickets that Pi's
  response with the same ID settles, in any order; a prompt's response means accepted
  (`PromptDisposition`), and its run ends at `agent_settled`, projected as
  `TurnCompleted` with Pi's own outcome rule, never at `agent_end`. Events are
  `portable::EventV1` with the new `portable::Provider::Pi`, with assistant text, built-in
  command and file tools, and optional native records. The first `get_state` binds the
  session ID and file, and a different one later ends the session with
  `Failure::SessionMismatch`. `PiSession::spawn_resumed` with `pi::Resume` adds
  `--session` and accepts only that exact session; launch arguments that choose a session
  (`--continue`, `--resume`, `--session`, `--fork` and others) are refused before
  spawning, and `pi::launch_with_options` never adds `--continue`. Extension dialogs
  (`select`, `confirm`, `input`, `editor`) carry single-use answers that expire after Pi's
  own timeout or 5 minutes; the adapter then cancels the ones that Pi still waits for.
  With `tools`, a launch whose MCP connections were prepared for another backend than
  `McpBackend::Pi` is refused before spawning. The records are made up after Pi 1.8.0's
  documents and type definitions (`pi::PROTOCOL_REVISION`) and tested against a fake
  peer; no Pi process was run. A command whose write misses its deadline ends the session
  with `Failure::DeadlineExceeded` whether the transport's deadline worker or the adapter
  notices first, also when the transport's `WriteDeadlineExceeded` error is read first;
  `WriteFailed` is only for other write failures. `dialog_bytes` and `event_bytes` count
  every copy of an ID that the adapter keeps, such as a dialog's in its registry key and
  in its token. `Debug` of `pi::Resume` shows neither its session ID nor its file, which
  are launch arguments, and `Debug` of `pi::Dialog` and `pi::Ticket` leaves out the
  dialog's ID, which is Pi's: read them with `Resume::session_id`, `Dialog::request_id`
  and `Ticket::id`.
- `session` hardening: `SessionEvents::recv_until` takes `&mut self`, like the async
  receives, so events reach the turn state in order. `interrupt` returns `NoActiveTurn`
  until an ACP or Claude prompt has been written, so it can't arrive before the prompt.
  An approval is stale once its turn's end has been received, on every protocol. An ACP
  `allow_once` or `reject_once` option whose `optionId` another option shares is never
  selected. A Pi prompt that an extension handled ends its turn only after `get_state`
  shows the same session. An expired startup timeout is always `DeadlineExceeded`.
  `SessionSpec`'s `Debug` no longer prints launch options, and a Pi dialog answer over
  the frame limit is refused before it's copied.
- `session` fixes, each with a changed contract:
  - ACP orders a queued cancel ahead of the next prompt even when a previous control
    write delayed it. ACP sends and Pi interrupts check the caller's deadline at admission.
  - A flushed Claude approval reply settles as `Written` even if shutdown precedes the
    dispatcher's next pass.
  - **`TurnEnd::rejected` for ACP** is set only for an error response that arrives before
    any update or request from the agent in that turn. An error after one is `Failed`
    with `rejected: false`: ACP's `session/prompt` stays open for the whole turn, so the
    agent can have done work first. Hosts that retried on `rejected` no longer repeat it.
  - **A Pi `interrupt`** returns `NoActiveTurn` unless the active run is the one that this
    turn's prompt started. Pi's abort names no run, so it could stop an extension's run
    while the turn's prompt was still unanswered or refused. The run is now checked
    together with the abort's admission, and an abort that is still unwritten is
    withdrawn in the same step that records the run's end
    (`pi::PiSession::abort_run`), so an abort that waited never stops a later run. Once
    it's written, Pi still stops whichever run is active when it reads it.
  - **`TurnEnd::rejected` for ACP no longer depends on when events are read.** The ACP
    adapter records the agent's own records while the prompt is outstanding, as it reads
    them. An update that the agent sent while idle, and that the host read only after
    `send`, made a refused turn end with `rejected: false`.
  - **An approval answer that ends a Codex connection** (an expired approval, or a full
    control queue) settles the tickets and closes the event stream only after the
    facade's lock is released. A task waker that called back into the session, such as
    `Session::failure`, could deadlock on that lock.
  - **A handled Pi prompt whose extension command failed** ends its turn as `Failed`, not
    `Completed`. Pi 1.8.0 answers it as handled after an `extension_error` for `command`.
  - **Text that names a session before the root's identity is known** (a new Codex thread
    or ACP session, read during the handshake) has no `reply()` text any more: it can be
    another thread's. A resumed session's root is known from the ID asked for.
  - **An approval answer on another thread** is admitted before the receive that returns
    its turn's end or refused as stale, never after it. A Claude answer could be written
    after its turn had ended.
  - **A request budget of one** (`pending_requests: 1`) no longer fails the Codex or ACP
    handshake with `WriteFailed`, or a handled Pi prompt with `Protocol`, now and then:
    the facade's own follow-up requests wait for a slot within their deadline. A handled
    Pi prompt's identity check that finds the budget full waits on a short-lived thread.
  - **A Pi refusal is never `TurnEnd::rejected`.** A `success: false` response to
    `prompt` ended the turn as `rejected`, which says that nothing happened. Pi 1.8.0 runs
    extensions' input handlers before it checks the model, its credentials and the active
    run, so a handler can have asked a question or acted before the refusal. The turn now
    ends as `Failed` with `rejected: false`. Hosts that retried on `rejected` no longer
    repeat that work.
  - **A Claude `result` that arrived before a `send` no longer ends that send's turn.**
    Results name no message, and the facade took the next one that the host read. A
    result that was queued while the session was idle, such as a background task's, and
    read only after `send`, ended the new turn at once and admitted another `send` while
    the prompt was still running. So did a result that still waited in the adapter's
    receiver, or arrived while the message waited to be written. The transport now
    records how many lines its reader had read when its writer takes a line, and the
    Claude adapter notes the last result among them for the message, also one that
    reached the receiver while the adapter was busy and is routed only after the write;
    the facade takes only a later one. A written message keeps its place in
    `claude::Limits::pending` until those lines are routed. A result that Claude had sent
    but the transport hadn't read yet when the write began still can't be told apart.
    **A line that waits in the receiver when a message is sent is now handled before the
    message is written**, also for `claude::ClaudeSession::send`: a wrong session ID
    among them ends the session with the message unwritten.
  - **A Claude `result` that names other user messages no longer ends a turn.** The
    facade sent its message without a UUID and took the first result after the write. A
    result of a turn that was already running when Claude read the message, or of one
    that an interrupt stopped after putting the message back, ended the turn and admitted
    another `send` while the prompt was still running. The facade now gives each message
    a random UUID (version 4, from `getrandom`, which `session` now depends on), and a
    result that names user messages (`user_message_uuids`, `user_message_uuid`) ends the
    turn only if that UUID is among them; an empty list names none. **A result that names
    no message is still taken by its place in the stream**, as before: older Claude
    versions name none, and Claude Code 2.1.337 names none in the result of a turn that
    no client message started, such as a background task's. That naming is read from the
    schema in the 2.1.337 program, and tested only against the fake agent. `send` returns
    `SessionError::Transport` if the OS gives no randomness. The Claude adapter checks
    the UUID against the parsed fields, including lists with more than 64 names.
  - **A Claude `interrupt` returns `NoActiveTurn` once the adapter has read the turn's
    result**, also while the host hasn't received the event that ends the turn. Claude's
    interrupt names no turn, so in that gap it could stop a later one, such as a
    background task's. The Claude adapter now records the result that ends the facade's
    message as it routes it, before it publishes the event, under the lock that admits
    the interrupt; the facade's turn end reads the same record. An interrupt admitted
    before that is still written, and Claude stops whichever turn is active when it reads
    it.
  - **Pi events name no session while an extension command can have switched it**, and
    their text is never the root's `reply()`. An extension command can switch sessions
    and write text before Pi answers its prompt as `handled`. The Pi adapter stamped
    those events with the bound session's ID, and the facade gave their text as the
    root's reply, before the identity check ended the session. Now
    `portable.context.session_id` is `None` from a prompt's write until its response,
    and after a `handled` response until a `get_state` that was sent after it reports the
    bound session again; one that was already on its way settles nothing. `started`,
    `queued` and refused prompts ran no command, so events after those responses are
    named again, and a run's own events always are. **A successful response without a
    disposition that the adapter knows (`PromptDisposition::Unknown`) is treated like
    `handled`**: it shows nothing about what ran, and a Pi that names the disposition
    otherwise, or not at all, can have run a command that switched sessions. The facade
    gives no `reply()` for an unnamed Pi event, and ends such a turn as `Unknown` only
    after its identity check. **Hosts of `pi::PiSession` must send `get_state` after a
    handled or unknown prompt** to get named events again, and text of the same session
    that arrived in that time has no `reply()`.
  - **Readiness can't report a failure after a turn was admitted.** The handshake made
    the session ready and settled the `ReadyTicket` in two steps, so a `send` and a
    `close` on other threads could come between them: the turn was admitted and every
    readiness waiter got `Err(Closed)`. Both now happen under one lock.
  - **An ACP agent's own request no longer ends a turn or a history replay.** The facade
    matched the `session/prompt` and `session/load` responses by method and request ID
    only, and an agent's request can carry both: the two directions number their requests
    separately. Such a request ended the turn as `Failed` while the adapter still waited
    for the real response. The ACP adapter now marks responses for the facade beside the
    event, with or without native envelopes; `acp::AcpEvent` keeps its three public
    fields, so it can still be built and matched without `..`.
  - **A Codex turn that ended before its `turn/start` response keeps its own status.**
    The facade read that status from the latest terminal turn, so another turn's late
    `turn/completed` in between made it `Unknown`. The Codex adapter now keeps each
    terminal turn's status until the next start.
  - **A Pi run that ends on a terminating tool call is `Completed`**, not `Unknown`. When
    every result of a run's last tool batch says `terminate`, as a final
    structured-output tool's does, Pi skips the follow-up response, so the last assistant
    stop reason is `toolUse`. The adapter's `TurnCompleted` status changes the same way.
  - **A write that misses its deadline is `SessionFailure::DeadlineExceeded` on every
    protocol**, whichever noticed first: the adapter or the transport's deadline worker.
    For Codex, ACP and Claude it was `Transport(Some(WriteDeadlineExceeded))` when the
    worker's report was read first, so the same expired write could end the session
    either way. `Session::failure`, `SessionError::Closed`, readiness and reply tickets
    (Claude's too, which now keep the session's transport detail) and the public
    `From<codex::Failure>` and `From<acp::Failure>` mappings all read it as a deadline.
    `SessionFailure::Transport` never holds that error now; the adapters' own failures
    for it, through `Session::native`, are unchanged. A deadline that passes between the
    adapter's check and the transport's admission of the write, which the transport then
    refuses, is `DeadlineExceeded` too: it was `WriteFailed` for Codex and ACP and
    `Transport(None)` for Claude (see Fixed).
  - **A Pi dialog can hold up `send`'s acknowledgement**, which the guide and rustdoc
    now say. An extension's input handler or command can ask before Pi answers `prompt`,
    which Pi does only once the dialog is resolved, so a short `send` deadline ends the
    session while the dialog's own deadline is still minutes ahead. A host whose user
    answers dialogs needs a `send` deadline that leaves time for that answer; the
    automatic policies and the example cancel dialogs at once.
  - **Codex `turn/start` responses that the facade asks for keep the turn's ID once**, in
    the event's portable context, which the event's byte charge counts. A second copy
    stayed uncharged, so with native envelopes retained a long turn ID could push the
    retained data past `CodexLimits::event_bytes`.
  - `cargo doc --features session` without `tokio` builds again with warnings denied.
- `pi::Snapshot::run_prompt` names the prompt request that started the active run, and
  `pi::Response::command_failure` (`pi::CommandFailure`) says whether Pi reported a
  handled prompt's extension command as failed: `Reported` if the prompt was the only
  unanswered one when Pi's record arrived, `Indeterminate` if several were, because that
  record names no request. The facade ends such a turn as `Failed`, or `Unknown` for
  `Indeterminate`.
- `pi::PiSession::abort_run(prompt_id, deadline)` aborts only the run that a prompt
  started. It's refused with `PiError::InvalidState` unless that run is active, and an
  abort whose run ended before its write is never written: its ticket settles with the
  new `pi::Outcome::RunEnded`. That holds until the transport's writer takes the abort: one
  that already waits in the transport's queue behind another write is withdrawn there,
  instead of being written into a later run. The withdrawal is part of the step that
  records the run's `agent_settled`, before `Snapshot::running` changes or the event is
  published, so the writer can't take the abort once the run's end can be seen. `abort`
  still stops whichever run is active.
- `pi::PiSession::close` returns with every ticket settled even when it races another
  close or the session's own failure. The second caller returned at once, before the
  first had settled them. A request that a close settled as `NotSent` is never written
  afterwards: the dispatcher could still take it between the close's classification and
  its removal, so a host that sent it again had Pi receive it twice.
- `rpc::RpcWriteReceipt::cancel_queued` withdraws a tracked line that the writer hasn't
  claimed yet, under the lock that the writer claims lines under. `true` means that no
  byte of it was or will be written: the receipt finishes with `NotWritten` and the new
  `RpcWriteFailure::Cancelled`, and its queue capacity is free again. It changes nothing
  for a line that the writer has claimed, a finished receipt or a transport that is gone.
- `session` now drives Pi too, and implies `pi`. The built-in `pi` profile declares the new
  `RpcProtocol::PiRpc`, and `session::profile_launch` starts `pi::launch_with_options` for
  a profile with the ID `pi`. The handshake is `get_state`; `with_resume` adds
  `--session <id>` and needs `get_state` to report exactly that ID (an ID that Pi wouldn't
  read as one is refused at spawn). A turn ends at the `agent_settled` of the run that its
  prompt started (`Interrupted` when `aborted`, else Pi's own stop-reason rule), never at
  an `agent_end` that Pi follows with a retry; a prompt that starts no run ends at its
  response, `Unknown` for `queued`, or at the identity check that follows it, `Completed`
  for `handled` and `Unknown` for an unknown disposition, and a `success: false` response
  is `Failed`, never `rejected`. `interrupt`
  sends `abort` only once the run has started (`NoActiveTurn` before); because Pi answers an abort only
  after the run settles, `interrupt`'s deadline is only checked there, and the turn
  timeout bounds the abort instead. Pi's extension dialogs arrive in the new
  `SessionEvent::dialog` as a `session::SessionDialog` (`DialogKind`, `NativeDialog`):
  typed `select`, `confirm`, `answer` and `cancel`, never an approval. No policy confirms,
  selects or types: `AutoDeny` and `AutoAllow` cancel each dialog at once and record it in
  the new `SessionEvent::auto_cancel`, and an unanswered dialog is cancelled at its
  deadline while the session goes on. `SessionSpec::with_pi_limits` sets the adapter's
  budgets, and `NativeSession::Pi` reaches it. **Migration:** `Session::spawn` and
  `profile_launch` no longer refuse `pi` with `Unsupported`; only `cursor` declares no
  protocol. The facade's Pi records follow the adapter's fixtures; it has been tested only
  against an offline fake agent on macOS, and no live Pi interoperability has been
  checked.

### Fixed

- Pi dialog expiry now queues a cancellation even when aborts or host replies fill the
  control queue. The cancellation uses the dialog budget until its write finishes.

- A buffered Claude result can no longer end a turn whose message the transport never
  wrote. Codex interrupts now target the turn identified by the facade's own start
  response, even while its completion and a successor's start are queued.
- ACP cancels and permission replies flushed before their write deadline now succeed
  when the dispatcher observes the receipt after the deadline.
- Pi prompts that exceed the frame budget once wrapped in JSON now consistently return
  `Error::InputTooLarge`.
- The `session_prompt` example enforces its 120-second deadline even with events queued.
- **A Claude interrupt that waits behind another control frame can no longer stop the
  next turn.** A message sent after `ClaudeSession::interrupt` now enters the transport
  after that interrupt, as an ACP prompt already follows an earlier `session/cancel`. The
  dispatcher wrote the message first while the control lane was busy, for example with an
  approval reply, so Claude read the turnless interrupt after the new message.
- An ACP update that the agent sent while idle no longer makes a later refusal look like
  a started turn (`TurnEnd::rejected: false`) when the dispatcher routes it only after it
  has handed the prompt to the writer. A record that the transport had read before its
  writer took the prompt isn't the prompt's.
- `AcpClient::close`, `ClaudeSession::close` and `Session::close` on those adapters
  return with every ticket settled when another close, or the dispatcher's own failure,
  is still settling them. The second caller returned at once, with tickets still
  pending. The Codex and Pi adapters already did this.
- `SessionApproval::allow`, `offers` and `ApprovalPolicy::AutoAllow` choose an ACP
  `allow_once` option whose ID is its own when an earlier `allow_once` option shares its
  ID with another option (`deny` likewise for `reject_once`). Only the first option of
  the kind was considered, so such a request was denied or cancelled.

- **A Codex, ACP or Claude request whose deadline passes just before the transport admits
  its write** now ends the session with the adapter's deadline failure
  (`codex::Failure::DeadlineExceeded`, `acp::Failure::DeadlineExceeded`,
  `claude::Failure::Deadline`), as when the adapter's own check sees it first. The
  transport refuses such a write with `InvalidInput`, and the adapters reported
  `WriteFailed` (Codex, ACP) or `Transport` (Claude), so the same missed deadline ended
  the session either way, depending on scheduling. The Pi adapter already did this. A
  Claude frame that the transport refused for any reason now settles with
  `may_have_been_written: false`, as it was never written.
- The default `claude::Limits` are valid on 32-bit targets, and so are the new
  `pi::Limits`. Byte budgets were capped as if they were multiplied, so Claude's 32 MiB
  budgets (and Pi's 64 MiB event budget) exceeded the cap by one byte there, and every
  default spawn returned `InvalidInput`. A byte budget may now be as large as
  `isize::MAX`; frame limits and counts keep their bounds. No 32-bit target has been
  built or run: the check is a unit test of the validators with a 32-bit bound.
- A Claude message or approval reply that the transport flushed before its deadline no
  longer ends the session with `claude::Failure::Deadline` when the dispatcher looks at
  it only after the deadline. The dispatcher decided that the deadline had passed before
  it read the write's receipt, then settled the ticket as `Written` and ended the session
  in the same step. It now reads the receipt first, as the Pi adapter does: `Written`
  means flushed before the deadline.

## [0.4.1] — 2026-12-05

This release also publishes `agent-link-config` 0.1.1, which requires core 0.4.1. Neither
changes an API.

### Added

- The Claude and Codex profiles have separation evidence: Claude 2.1.337 and Codex 0.174.0
  kept separate logins in two config folders on macOS arm64, on 2026-12-05. So
  `agent-link-config` offers extra accounts for them there: tested for those versions,
  untested for later ones, and blocked for earlier ones and on other platforms.
  [Results](docs/agent-launch-validation.md#separate-accounts)

### Changed

- The live separation test (`config/tests/separation_live.rs`) runs with any installed
  version, and records that version. It gives the sign-in command the terminal's own
  device instead of `/dev/tty`, which Bun-built CLIs such as Claude can't use on macOS.

## [0.4.0] — 2026-12-05

This release also introduces `agent-link-config` 0.1.0. When migrating from core 0.3.1,
add `modes` and `config_options` to exhaustive `acp::Snapshot` literals, or use
`..Default::default()`. Pass an `RpcSpawnSpec` directly to adapter constructors if an
explicit `.into()` becomes ambiguous.

### Added

- `agent-link::tools` has pure checks that create no files: `McpServer::check` and
  `AgentTools::check` for the limits that every backend shares, and
  `AgentTools::check_backend` for one backend's own rules. Their errors,
  `ToolsProblem` and `McpConflict`, name the server, part and rule, and never a value.
  Attachments use the same checks, with the same messages. The fixed limits are public:
  `MAX_MCP_NAME_BYTES`, `MAX_MCP_ARGS`, `MAX_NAMED_VALUES` and `RESERVED_ENV_PREFIX`.
  [Application tools](docs/application-tools.md)

- `agent-link-config` saves, replaces and removes MCP servers, and turns them on or off
  for each instance. A save checks the document's rules and `agent-link`'s shared limits
  for the changed server, including every value the change sets, and checks its name
  and size against the rest of the configuration. Schema version 4 preserves existing
  MCP data and allows one server to be repaired at a time. Shared conflicts detectable
  from saved settings block affected sessions and terminals before any secrets are read.
  Launches then validate the selected servers with their actual secret values. Secret
  values follow the instance variables' rules. Each `previous_name` links to one saved
  entry. A new scheme, host or port (compared as parsed URLs) needs every secret header
  again (`ChangeProblem::NewOrigin`). One agent's own rules never stop a save or a check: the
  snapshot shows an `mcp_conflict` that names each conflicting server on each affected
  instance, and only its sessions and terminals fail. Codex servers can't set variables
  that its launch, the instance or its driver's fields decide. Claude, Codex and Pi have
  MCP in app sessions and terminals, and OpenCode in app sessions. A launch's subset must
  name servers that are on for its instance (`MissingMcpServer`, `DisabledMcpServer`).
  Launches read the secret values up to the shared size, check everything again
  (`MaterializeError::McpConflict`) and own the private files until the process ends. A
  secret change keeps its reservation guards until its commit returns.
  `MutationOutcome::created_mcp_server` and
  `MutationResponse::with_created_mcp_server_id` give a new server's random ID.
  `MutationError::McpUnavailable` is gone.
  [Settings changes](docs/workspace-crates.md#changing-settings)

- `agent-link-config::DriverRegistry::builtin_wrapped` builds the built-in drivers with each
  profile passed through a function first. The driver keeps the built-in version line and
  fields. Live validation tests use it to give a profile evidence it doesn't have yet. The
  function must keep each profile's ID. Settings edits and launch previews use fixed
  text when a replacement profile returns a free-form argument error.

- `AgentProfile::shared_login_dirs` names folders in the home folder that a CLI reads
  whatever its config folder is, and that can sign it in. Its default is empty. Claude's
  is its Anthropic profiles folder, `.config/anthropic` (`AppData/Roaming/Anthropic` on
  Windows). In `agent-link-config`, an extra account is blocked while one exists, with
  `FolderProblem::SharedLogin` and the snapshot reason `shared_login`, as for a shared
  folder. Main accounts aren't affected. The check uses the inherited home, and the
  account's processes get that home as a set value, so login shell startup files can't move
  it. A home that isn't absolute blocks the account with `FolderProblem::HomeUnknown`.
  Creating an extra account is refused too, with `MutationError::AccountFolder`, so none is
  saved that would be blocked at once. So is one whose folder would be in a shared login
  folder, even through a link. Missing names are compared without case unless macOS
  reports a case-sensitive disk, so on other systems a folder that differs only in case
  is refused too. A path whose parent is a file can't hold a login, so
  it doesn't block. A driver's `new_accounts` doesn't show this yet. A moved `%APPDATA%` on
  Windows isn't handled yet.
  [Profile facts](docs/permissions-and-probes.md#profile-facts)

- `agent-link-config::StatusCoordinator::new_account_version` checks the version of a
  driver's default program for a new account in one of the coordinator's three check
  slots, so a host never runs more than three agent processes at once. It goes before
  queued checks, waits up to the given time for a slot, and otherwise leaves the queue and
  returns `CheckFailure::Timeout`. No worker starts it after that time, even one that
  takes the queue first. A check that has started always finishes. Each call is a
  new check, without the engine's keys, routing or login-storage variables.
  It finds the program with the driver's registered launchers, which fall back to its ID
  as launches do. `CheckRunner::new_account_version` runs it, and returns `None` by
  default.
  [Status and model checks](docs/workspace-crates.md#status-and-model-checks)

- [Adding an Agent](docs/adding-an-agent.md), a guide to adding an agent CLI: its profile,
  compatibility evidence, model lookup, driver and form fields, and tests. It explains that
  an empty `AgentProfile::efforts` doesn't mean that every effort is refused, that a profile
  without evidence counts as untested, and that agents whose fields use the supported kinds
  need no settings UI changes.

- `agent-link-config::instance_binding` returns an instance's current conversation
  binding without resolving a launch. It ignores every setting that isn't part of the
  binding. A host that starts a launch it resolved earlier can use it to check that the
  account hasn't changed. [Launch resolution](docs/workspace-crates.md#launch-resolution)

- `agent-link-config::ModelChoice` is a model and its effort, which are always chosen,
  saved and replaced together. `effort` can be `null`, which means the model's own
  default, but it can't be missing. Instances, snapshots and launch overrides have one
  `model_choice`, and `set_instance_model_choice` changes it. The last choice wins as a
  whole, and an unsupported effort stops the launch. Version 1 of the saved settings
  kept them separately, and is upgraded to version 2 with every model and effort
  unchanged. [Launch resolution](docs/workspace-crates.md#launch-resolution)

- `agent-link-config::SnapshotPublisher` builds the JSON snapshot that a settings UI shows,
  and gives it a version that changes only when its content does. The new
  `StatusCoordinator::observe` reads the settings and their checks at the same revision.
  Snapshots never have a known secret's value, and locked ones have no settings.
  `MutationResponse`, `AgentSettingsError` and `RefreshRequest` complete the contract. Its
  JSON examples cover every variant. `CheckedStatus::folder_problem` says why an
  account's folder is blocked, including when it's shared. A driver's `new_accounts` is
  `blocked` only when no version could allow accounts, and otherwise `unknown`: no check
  in a snapshot runs without the engine's keys, routing and login-storage variables, as a
  new account's does. If a change's error has a
  code, that change wasn't saved. If a snapshot showed a check or lookup, a notice says
  when it ends. If the settings couldn't be read or were locked, that's
  `CheckChange::Withdrawn`, so `Status` always means that a check finished. Withdrawn
  work stays paused until one of the host's own calls reads the settings. A withdrawn
  run that's still going never restarts it, because that could repeat without a limit.
  **Plain values in fields that this version doesn't know are
  shown, and could be secrets.** That's a deliberate decision for v1.
  [Settings snapshots](docs/workspace-crates.md#settings-snapshots)

- `AgentProfile::default_model_alias` gives the entry in an agent's model list that only
  means its default model. Claude's is `default`. By default, it's `None`, so existing
  profiles still build. `agent-link-config` leaves that entry out of snapshots, unless
  an instance uses it. [Profile facts](docs/permissions-and-probes.md#profile-facts)

- `agent-link-config::StatusCoordinator` shares three synchronous workers between status
  checks and model lookups, refreshes launch-blocking evidence and fences results across
  settings changes and sign-in exits. Manual and sign-in requests survive replacement
  and temporary status failures. Their lookups can update a competing cache row.
  A conflict with an unchanged row reports a cache error. Host working directory changes,
  shell PATH churn and inconclusive version checks preserve matching cached models. Engines
  whose inherited provider credentials, routing, login or `model_list_env` variables,
  such as OpenCode's `OPENCODE_CONFIG_CONTENT`, differ never share a model list, and
  neither do engines with other login shells. On Unix, a context without a shell gets the
  process's login shell once, when the coordinator is created. The
  cache keeps only a digest of those values. If the host's repository panics during a
  check or lookup, that is reported as `CheckFailure::Worker`, and later calls, including
  `shutdown`, still work. Targeted probes expose `ProbeObservation::start_failed`
  for a confirmed start failure. [Coordinator integration](docs/workspace-crates.md#status-and-model-checks)

- Profiles expose `managed_launch_env` and `excluded_model_env` for inherited launch settings,
  and `model_list_env` for other inherited variables that can change a model list.
  `SignInCommand::direct_args` builds direct sign-in arguments. `probe_profile_guarded`
  preserves version lines and lets hosts check admission before the login command.
  `EnvPolicy::child_var` reads the effective child value and `env::same_key` compares
  variable names using platform semantics.

- `agent-link-config::SettingsStore::materialize` prepares sessions, terminals, sign-in,
  status and model lookups using the resolved instance's executable, PATH and credentials.
  Extra-account probes check folder identity before each command and version evidence
  before checking sign-in. **OpenCode app sessions need a known CLI version**, or fail with
  `MaterializeError::UnknownVersion`, and like an extra account they only start the file
  that it came from, or fail with `MaterializeError::UncheckedProgram`. Version checks read
  both OpenCode 1.18.25's bare `1.18.25` and 2.4.2's `opencode v2.4.2`. OpenCode 2.4.2
  ignores the profile's `OPENCODE_PERMISSION`, so from 2.0 they add an allow-all V2 rule to
  the end of the inherited `OPENCODE_CONFIG_CONTENT`, keeping its other settings. That rule
  was tested live only for file reads. Config that can't take it fails with
  `MaterializeError::Environment`. [Starting an instance](docs/workspace-crates.md#starting-an-instance)

- `agent-link-config::resolve` resolves layered launch settings, account decisions and
  conversation bindings without accessing a CLI or a secret store. Extra-argument edits
  and launches share quoting and conflict checks, and an argument field's edit is checked
  with the saved extra arguments too. `resolve_pinned` replays the original
  selections on follow-up turns. Registered profiles can report a
  displayable conflict using `Error::ManagedArgument`. An app session's preview comes from
  the same builder as its launch, so Claude's shows the persistent stream-json command.
  [Launch resolution](docs/workspace-crates.md#launch-resolution)

- Built-in Google Antigravity CLI profile (`antigravity`, launcher `agy`). Use
  `AcpClient` with `agy acp` for structured prompts and exact-session restore,
  or `Terminal` for a user-operated raw PTY. The installation probe leaves
  sign-in unknown, and `AgentTerminal` rejects this profile before spawn.
  [Local-peer evidence](docs/antigravity-validation.md)
- `AgentProfile` now describes each agent for a host's settings: `display_name`,
  `homepage`, `config_dir_env`, `api_key_env`, `routing_env`, `login_storage_env`,
  `sign_in_command` and `separation_evidence`. `check_user_args` and `check_user_env` check
  the arguments and variable names that an operator adds. Built-ins refuse ones that change
  access or something the host manages, and routing arguments. Errors never repeat a value.
  All of these methods have defaults, so existing profiles still build and accept all
  input. Launches check only the new extra arguments described below. The new types are
  `SignInCommand` and `SeparationEvidence`. **No profile has separation evidence yet, so
  separate logins are unproven for every agent.**
  [Sources, gaps and rules](docs/permissions-and-probes.md#profile-facts)
- Launches can now choose a program, model, effort and extra arguments. Default launches
  haven't changed, and unsupported choices return `Error::Unsupported` before anything
  starts.
  - `RpcLaunchOptions` has `launcher_override`, `model` and `extra_args`. Its `Debug`
    output hides the model and extra arguments. **A finished launch's `Debug` output still
    shows every argument.**
  - `RpcLaunch::for_profile` builds an RPC launch and first refuses any choice that the new
    `AgentProfile::rpc_overrides` (`RpcOverrides`) doesn't report. It reports none by
    default, so an older host profile can't ignore one. `AgentTools::rpc_launch` now uses
    it. **Calling `rpc_launch_with_options` directly skips this check.** Claude, Codex and
    Pi accept all of these choices. OpenCode and Antigravity don't accept a model over RPC,
    and Cursor has no RPC launch. Codex app sessions get the model and effort as TOML
    strings, but a resumed thread keeps its saved ones.
  - `claude::launch_with_options` adds these choices to the launch from `claude::launch`,
    which hasn't changed. It never adds a resume argument.
  - `DirectLaunchBuilder` builds the full command for a terminal that runs the agent
    without a shell, including permissions, trust, tools and these choices.
  - Extra arguments must pass `check_user_args`. An extra `--` is refused where it could
    hide the launch's own arguments. After custom permission arguments, the first extra
    argument must be an option, because a bare word or negative number could change the
    permissions.
  - **On Windows, `cmd.exe` runs `.cmd` and `.bat` files, and direct launches don't escape
    arguments for it.** Unless the program is the full path of an existing `.exe`,
    `DirectLaunchBuilder` refuses control characters, `% ^ & | < > ! )` and an odd number
    of `"` in each argument it adds, and in the program override. The `.exe` exception
    doesn't cover what that program starts itself, and is checked only when the plan is
    built. Direct commands that hosts build themselves aren't checked. None of this has
    been run on Windows.
  - Added options go before the `--` that ends the launch's own options. The new
    `AgentProfile::options_end` finds it. By default, it's the first standalone `--`.
    Claude, Pi and Antigravity skip one that is the value of an option they list.
    `AgentTools::rpc_launch` now puts its options there too, instead of refusing the
    launch. It still refuses if that would leave a session option after the `--`.
    Launches that use none of these choices or tools keep their exact arguments.
  [RPC launches](docs/rpc-and-native-adapters.md#choosing-the-program-model-and-extra-arguments) ·
  [Direct launches](docs/agents-and-delivery.md#direct-launches)
- The new `program` module (feature `agent`) finds an agent's program and the final `PATH`
  for its process. **Launches and checks use the result only if the host passes it on.**
  - `find_program` returns a `ResolvedProgram` or a `ProgramError`. Only
    `ProgramError::NotFound` means that the program is missing.
  - On Unix, it runs startup files in the same login shell as an RPC launch. A `PATH` set by
    the caller replaces theirs, and `path_prepend` goes in front. **If there is neither a
    `PATH` from the caller nor one exported by the login shell, it returns `NoPath`.**
    Aliases, shell functions, files that this user can't execute, and empty or relative
    `PATH` entries are never used, and `~` in `PATH` isn't expanded. **If the program is
    only in a `~` entry, it returns `TildeInPath` instead of `NotFound`.** Shell output is never
    returned, and more than 64 KiB of it fails the lookup. Inherited shell functions and
    options can make a lookup fail, but not change the answer: the script turns off
    `xtrace` and `allexport`, and removes functions that could replace its commands, and
    Rust confirms each result with a second search. `ResolvedProgram`'s `Debug` hides `PATH`.
  - A process left running by a startup file doesn't block a lookup. It's killed up to 0.2
    seconds after the shell exits, so that one like `tee` can pass on the shell's output,
    unless it moved to another process group or session. If it did, it can't
    write to the shell's output after the lookup: it gets `SIGPIPE` or an error.
  - `SHELLOPTS` is never passed to `/bin/sh`, or to the login shell unless the caller sets
    it, so that Bash can't cut down the user's history file as it starts.
  - Program names reach the script in variables, so the login shell's line holds only ASCII
    text. No locale can make the shell run part of a name as code.
  - On Windows, it uses the `PATHEXT` that the policy gives the child, and skips relative
    entries. This hasn't been run on Windows.
  - Version-manager shims are returned as they are, and can still choose a version each time
    they run.
  - The new `EnvPolicy::configured_path` returns only a `PATH` that the caller set.
  [How it works, errors and limits](docs/permissions-and-probes.md#finding-a-program-program)
- An RPC launch can now keep its environment after Unix login-shell startup files run, with
  the new `final_env::FinalEnv` (feature `agent`). **Launches without one haven't changed.**
  - It sets the exact final `PATH` from `find_program`, and sets and removes everything in
    the launch's complete `EnvPolicy` again. `EnvPolicy` removals still win.
    `FinalEnv::without_inherited` removes more names, unless the launch sets them. Other
    variables from startup files stay, with a few documented exceptions. **On macOS, these
    include `DYLD_` variables. With a login shell, `SHELLOPTS` is never passed on.** That
    stops an inherited `xtrace` from showing values, and Bash from cutting down the user's
    history file as it starts. The policy can't set `SHELLOPTS`, but it can remove it, so a
    launch can use the same policy as its `find_program` lookup. The program must be an
    absolute path.
  - Values are never in process arguments, and the script never prints them. **A startup
    file that turns `xtrace` on can still print the values that it uses.** The process ID,
    group and cleanup don't change, and the script never changes arguments, whatever the
    locale. If a value is lost or changed, the program doesn't start.
  - **The program's path and its arguments are never in the login shell's line.** They go
    through temporary variables, and the line holds only ASCII text. With Bash or ksh as the
    login shell, and a locale such as Shift-JIS, Big5, GBK or EUC, a line with other text
    in it can fail, change arguments, or run part of an argument as code. **Launches
    without a `FinalEnv`, and launch lines typed into a terminal's shell, still have their
    arguments in the line, as before.** If an argument is lost, the program doesn't start.
  - The new `rpc::RpcSpawn` holds an `RpcSpawnSpec` and an optional `FinalEnv`, with its own
    `preflight`. `RpcChild::spawn`, and both constructors of `ClaudeSession`,
    `CodexAppServer` and `AcpClient`, now accept `impl Into<RpcSpawn>`, so an
    `RpcSpawnSpec` still works. **A call that relied on the old type, such as
    `RpcChild::spawn(value.into())`, now needs a type annotation.**
  - `final_env::check_name` finds names that a shell can't keep, such as `UID`, on every
    platform. Before anything starts, a launch with a `FinalEnv` returns the new
    `Error::EnvName` with an `EnvNameError` for a name that it can't use.
  - Windows sets the same values directly. This hasn't been run on Windows.
  [How it works, errors and limits](docs/permissions-and-probes.md#keeping-the-final-environment-final_env)
- `probe::probe_profile_detailed` checks one instance, using the new `ProbeTarget`: the
  result of `find_program`, and the instance's environment. Both checks run that exact
  program. On Unix, startup files can't change it, `PATH` or anything that the environment
  sets or removes.
  - Readiness is `Missing` only if the lookup returned `ProgramError::NotFound`, on every
    platform. Other lookup errors and start failures are `Unknown`. The new
    `ProbeReport::lookup_error` has the lookup's error. If a variable name can't be used,
    nothing starts, and the outcome is the new `ProbeOutcome::InvalidEnvironment`.
  - Signed-out text doesn't count if the version check printed it too, because startup files
    print before both checks. Text that they print only before the login check can still be
    mistaken for its answer.
  - On Unix, these checks don't wait for a process that a startup file or the CLI leaves
    running, even if it keeps the output open. Output that such a process passes on too
    slowly can be lost. The new `ProbeObservation::output_cut_short` says that reading
    stopped early, and a last line with no line ending is then left out. **So a version is
    whole or missing, never cut off.** The grouped checks still wait for the output to
    close, as before.
  - With a login shell, the grouped checks (`probe_agents` and `probe_agents_detailed`) now
    remove an inherited `SHELLOPTS` too, unless the policy sets it. With `xtrace`, Bash
    printed what its startup files ran, values included, into `version_output`. A startup
    file can still export one, and `ProbeMode::Direct` still passes an inherited one on.
  - None of this has been run on Linux or Windows, or with Fish.
  [How it works and limits](docs/permissions-and-probes.md#checking-one-instance-probe_profile_detailed)
- `ProbeReport::sign_in_method` shows how an account is signed in, for all probes. The new
  `SignInMethod` has only the types that a recorded check has confirmed: Claude with
  claude.ai, and Codex with ChatGPT. Everything else is `Unknown`, which never means signed
  out. Profiles list exact output in the new `AgentProfile::sign_in_markers`
  (`SignInMarker`), which is empty by default, and never see login output. A JSON marker
  counts only if the whole object is valid JSON. **No email
  address, plan, organisation or other login output is kept.**
  [Types and rules](docs/permissions-and-probes.md#sign-in-types-signinmethod)
- `ProbeOptions::version_only` runs only `--version`, for an account that mustn't be used.
  The default is `false`.
- The new optional `probe-models` feature adds `probe::probe_models`, which asks one
  instance's agent which models it offers. **It never sends a prompt, starts a conversation
  or signs in.** It's separate, so `probe` gains no dependencies. It adds `probe`, `claude`,
  `codex` and `tempfile`.
  - It takes a `ProbeTarget`, and uses the same program and final environment as
    `probe_profile_detailed`. Each lookup has one deadline (30 seconds by default), a
    private empty folder, and only isolation settings that a live test has shown to work.
    **OpenCode runs plugins from the folders above its own by default,** so its lookups
    always set `OPENCODE_CONFIG_PROJECT_DISABLE=1`. On Unix, the folder is only created
    where nobody but this user and root can change any folder above it: in the temp folder
    or `XDG_RUNTIME_DIR`. Otherwise, the error is `FolderUnavailable`. Each lookup
    always closes the agent's process group, but not a process that left it.
  - Claude answers `initialize`, Codex lists its models in pages without a thread, and
    OpenCode, Pi and Antigravity have list commands. Cursor and other profiles start
    nothing, and return an empty list marked `ModelSource::Fallback`.
  - `ModelList` has each model's ID, and its label, efforts and defaults if the agent
    reports them. Repeated IDs are removed. Any output that can't be read, or that goes over
    a limit, is a `ModelProbeError`, and never an empty list. If Pi says that there are no
    models, or OpenCode prints nothing, the error is `NoModels`. One OpenCode ID with a
    space makes its whole list unreadable. Stdout is limited to 1 MiB, and lists to 1,000
    models and 20 Codex pages.
  - **If a startup file prints to stdout, the lookup fails.** A line that fits OpenCode's or
    Antigravity's format can still be read as a model.
  - Errors, logs and `Debug` never include output, and `Debug` hides models too.
  - It has only been tested with made-up samples and scripted agents, on macOS.
  [How it works, errors and limits](docs/permissions-and-probes.md#looking-up-models-probe_models)
- `CodexAppServer::model_list` asks for one page of models. It needs initialization but no
  thread, and never blocks a turn. Each page is checked before it's returned. If it isn't
  answered in time, or its page is invalid, only its own ticket fails, and any turn
  continues. If it isn't fully written by its deadline, the connection still ends.
  [Codex methods](docs/rpc-and-native-adapters.md#lifecycle--methods-codexappserver)
- The new optional `serde` feature adds `Serialize` and `Deserialize` to `SignInMethod`,
  `ProbeResult` and `RuntimeReadiness`, which are fixed values with no text from a CLI. With
  `probe-models`, it also covers `ModelList`, `ModelInfo`, `ModelSource` and
  `ModelProbeError`. Lists keep only names from the agent's list. No other type has it.
  [Formats, and why no other type has it](docs/permissions-and-probes.md#saving-and-sending-results-serde)
- The new `agent-link-config` workspace crate describes agents for a host's settings UI. Its
  `DriverRegistry` covers each one's transports, models, efforts, sign-in, account support
  and form fields. `Host` checks the host's roles, accounts folder and secret store.
  `SettingsStore` loads the settings from the host's `SettingsRepository`, creates or
  upgrades them, and locks ones that are damaged or from a newer release. Its `mutate`
  makes one change from JSON, and saves it only if the revision hasn't changed. It refuses
  a model name that launches can't pass (`ChangeProblem::UnsupportedModel`) and an empty
  secret, which launches treat as missing. It creates
  a private folder for each new account, and keeps it even if the save fails. On Unix, it
  refuses an accounts folder that other users can change, or replace through its path.
  `account_decision` decides which CLI versions allow extra accounts. A version only
  admits an extra account for the file that it came from: status checks report it as a
  `ProgramIdentity` (`checked_program`), and a launch, sign-in or model lookup whose program
  lookup finds another file, or has none, fails with `MaterializeError::UncheckedProgram`.
  A status check also skips its sign-in command if the file changed after its version
  command. Versioned secrets use
  macOS Keychain with the optional `keychain` feature or an explicitly configured
  private plaintext directory. The repository journal supports crash recovery, timed-out
  writes and cleanup of retired versions. Each reference records which Keychain service or
  plaintext folder has it (schema version 3), and only that store reads or deletes it.
  `claim_secret_cleanup` gets the exact store, so engines that share the settings but use
  different folders or services never drop each other's rows while the values stay behind.
  References saved before version 3 belong to any store of their kind, but their cleanup
  only finishes after a store reports that it removed something (`SecretStore::delete`
  returns `SecretDeletion`), so another store of that kind can't drop their rows while the
  values stay. All of a save's secret writes share one 30-second limit, so a save with
  several new values never waits longer than one could. A saturated worker still accepts
  removals, and
  unsupported Keychain builds reject new credentials before reserving journal entries.
  [Guide](docs/workspace-crates.md#agent-link-config-config)
- `AgentProfile::default_config_dir` gives the config folder that the CLI uses if
  `config_dir_env` isn't set, as a path in the home folder. Claude, Codex and Pi have one,
  and their transcript code now uses the same values, so it still reads the same folders.
  For the other built-ins, it isn't known. By default, it's `None`, so existing profiles
  still build. [Profile facts](docs/permissions-and-probes.md#profile-facts)
- `AgentProfile::efforts` lists the efforts that a profile's launches accept. The built-ins
  check launches against the same lists, and still accept the same efforts. By default, it's
  empty, so existing profiles still build. **An empty list doesn't mean that every effort is
  refused.** [Accepted levels](docs/agents-and-delivery.md#pty-model-and-reasoning-effort)
- `AcpClient` can now change a session's model, effort and mode, if the agent offers them.
  `session_set_config_option` and `session_set_mode` send ACP's stable
  `session/set_config_option` and `session/set_mode`.
  - Only choices that the agent currently offers are sent. Anything else returns the new
    `AcpError::NotOffered`. Boolean options aren't supported. Until the agent answers a
    change, another change or a new prompt returns `AcpError::Busy`.
  - The new `Snapshot::modes` and `Snapshot::config_options` have the latest values, in
    ACP's own format, and `Snapshot::config_option` finds an option by category. An
    invalid report makes them `None` without ending the session. **Code that builds a
    `Snapshot`, or matches all of its fields, must now handle these two.**
  - `RpcLaunchOptions::model` still returns `Error::Unsupported` for OpenCode and
    Antigravity, because their model is set after the session starts.
  - In a sandboxed session with a dummy key, Antigravity 1.5.20 accepted and reported
    model, effort and mode changes. **No prompt was sent, so that doesn't show that a turn
    uses them.** This hasn't been tested with OpenCode.
  [How to use it](docs/rpc-and-native-adapters.md#acp-models-and-modes) ·
  [Antigravity results](docs/antigravity-validation.md#models-effort-and-modes-1520)
- Antigravity launches and probes now turn off automatic updates by default, whatever the
  permissions. They set `AGY_CLI_DISABLE_AUTO_UPDATE=true`, unless the host sets or removes
  it. `check_user_env` now refuses it from operators. Probes get such variables from the
  new `AgentProfile::no_update_env`, which is empty by default. Google documents the
  variable, but **no test has shown that it stops an update**. Codex launches haven't
  changed. According to the 0.172.0 source, the setting that they already use also avoids
  the background server, which has its own updater.
  [Details and limits](docs/permissions-and-probes.md#automatic-updates)
- `ClaudeSession::spawn_resumed` lets hosts choose when a resumed session's ID is checked,
  with the new `claude::ResumeCheck`. **The strict check is still the default, and sends
  no message or interrupt before the expected ID arrives.**
  - `ResumeCheck::AfterFirstInput` is for sessions where Claude reports its ID only after
    the first message, as 2.1.332 does with `--safe-mode`. It accepts one message, then
    refuses other messages and interrupts until the expected ID arrives. An ID that arrives
    before the message is checked too.
  - A different ID, or a result without the expected one, ends the session with
    `Failure::Protocol`, and is never reported as a completed turn. If the ID doesn't
    arrive by the message's deadline, the failure is `Failure::Deadline`. **So that deadline
    must also leave time for the ID.**
  - **If the session fails, the message may already have been sent, even to the wrong
    session.** It's never resent.
  - `AfterFirstInput` has only been tested with a fake peer.
  [Both checks](docs/rpc-and-native-adapters.md#checking-a-resumed-sessions-id-resumecheck)
- A profile can now leave one kind of startup dialog to the user while steering still
  answers the others. The new `AgentProfile::leaves_dialog_to_user` is `false` by default,
  and `TrustPolicy` is unchanged, so **existing profiles and time limits work as before**.
  - `AgentProfile::leaving_trust_to_user` returns a copy of a profile that leaves only the
    trust dialog to the user, or `None` by default. Of the built-ins, only Claude has one.
    It still accepts the bypass-permissions warning if the original profile does, however
    long the user takes to answer the trust dialog.
  - A dialog left to the user never gets an automatic key, even if the profile suggests
    one. **A profile that wraps another must pass `leaves_dialog_to_user` on.** The agent
    isn't ready until the dialog is over, and `blocking()` still ends at its normal time.
    **After a profile panic, or if the dialog can't be read on the screen any more, the
    agent can become ready while it's still open.** When the dialog is over, `trust_watch`
    and all key limits start again. Until the new `trust_watch` ends, a blank screen isn't
    ready, even if an earlier dialog was answered.
  - The dialog can be on the screen or only in the raw output. **One found only in the raw
    output keeps `AgentState::TrustPrompt` until the composer or a different dialog
    appears, or the agent exits.** Once it's over, its old output doesn't count as a new
    dialog. In rare cases that rely only on raw output, a newer dialog can be missed, or an
    older one of another kind can get a key.
  - It hasn't been tested with a real Claude.
  [Rules and limits](docs/agents-and-delivery.md#leaving-a-startup-dialog-to-the-user)
- Recorded how Claude 2.1.332, Codex 0.172.0, OpenCode 2.4.2, Pi 1.7.0 and Antigravity
  1.5.20 launch on macOS arm64. The model lookup samples are made up and show only each
  list's format. **The OpenCode profile's `OPENCODE_PERMISSION` value doesn't give the main
  session full access in 2.4.2**, which appears to ignore it. That last part comes from
  reading the binary, not from a live test. **Setting `OPENCODE_CONFIG_CONTENT` to a V2 rule
  that allows every action gave the main session and a direct subagent full access** for a
  file read that normally asks. Other rules can override it, and no profile uses it yet.
  Resumed Codex threads keep their saved model and effort instead of using `-c`
  values.
  **With `--safe-mode`**, Claude reports a resumed session's ID only after the first
  message. A hook can report it earlier, so accept either order and always check the ID.
  With `modelProvider: "gemini"` in a temporary home, Antigravity started a session with a
  dummy `GEMINI_API_KEY` but not without one. No real key was tested. The opt-in tests are
  in `tests/evidence_live.rs`, and each runs only when `AGENT_LINK_EVIDENCE_CHECK` names
  it. Claude's resume order with `--safe-mode`, and the ACP results below, are also in the
  profiles' compatibility metadata.
  [Results and limits](docs/agent-launch-validation.md)
- The OpenCode and Antigravity profiles' compatibility metadata has these ACP results from
  the same live checks. OpenCode 2.4.2 advertised `session/resume` and `session/load`,
  restored the exact session with both and rejected a made-up ID. Its permission requests
  offered `allow_once`, `allow_always` and `reject_once`, in that order, and the V2 rule
  that `agent-link-config` adds gave full access for file reads in the main session and a
  direct subagent. Antigravity 1.5.20 advertised both methods, but restored nothing. **Both
  offered model and effort config options, but no check changed one,** so launches still
  refuse a model. A synthetic ACP peer scene plays OpenCode's recorded shapes, including a
  subagent's updates and requests, which have the main session's ID and an
  `_meta["opencode/child-session"]` mark.
  [ACP sessions for OpenCode](docs/rpc-and-native-adapters.md#opencode)

### Changed

- Claude's variable lists now include the names in 2.1.336 that hold a credential or
  choose a route, such as `CLAUDE_CODE_MARL_SORREL`, `AZD_CONFIG_DIR`,
  `AWS_SECURITY_TOKEN` and the bridge and artifact tokens and URLs. Extra accounts and
  model lookups remove them.
  [Profile facts](docs/permissions-and-probes.md#profile-facts)

- The Claude, Codex, OpenCode and Pi profiles' `compatibility()` has a new live-check
  record for each installed version that a host's finished app-session driver ran:
  2.1.337, 0.172.0, 2.4.2 and 1.7.0 on `macos-aarch64`. Each covers a prompt, an
  unattended action, an exact-session reopen with a follow-up, a model lookup and a
  local stdio MCP call. The report also has Antigravity 1.5.20's run, and the model and
  effort results in app sessions and terminals.
  [Finished app paths](docs/agent-launch-validation.md#finished-app-paths)

### Fixed

- PTY submit verification now keeps a fixed deadline for each Enter when output runs
  ahead of the monitor. If no current, stable composer proves a verdict at expiry,
  the result is `SubmitUnverified` and no Enter retry is attempted.
  [Agent delivery](docs/agents-and-delivery.md#sendoptions)

- A direct Windows PTY supplies its live launch root to the controller's heuristic
  foreground check. With explicit `ForegroundPolicy::AcceptHeuristic`, the controller
  can observe and answer questions on that terminal.
  [PTY questions](docs/agents-and-delivery.md#best-effort-ambient-questions)

- A refused or timed-out loopback connection to an OpenCode TUI server now reports
  `NotListening`. Startup retries continue on the next wake, including on Windows
  where connecting to an unused port can time out.
  [Ambient turns](docs/pty-ambient-turns.md#opencode)

- Program lookup verifies that an exported `PATH` reached the lookup script when
  `/bin/sh` automatically exports a default, as some BusyBox builds do. If it cannot
  confirm an exported path, it returns `NoPath`.
  [Finding a program](docs/permissions-and-probes.md#finding-a-program-program)

- Corrected the documented cleanup scope for probes and model lookups. Windows
  process-tree cleanup is best effort and is skipped when the direct child's exit
  is already confirmed. Descendants can survive the lookup or check.
  [Permissions & Probes](docs/permissions-and-probes.md#looking-up-models-probe_models)

- **`ClaudeSession::spawn`, `spawn_with_options` and `spawn_resumed` now refuse a `--` in
  the launch's arguments when they're given a resume ID**, with `Error::InvalidInput` and
  before starting anything. They add `--resume=ID` last, so after a `--`, Claude read it as
  a prompt and started a new session. With `ResumeCheck::AfterFirstInput`, the first
  message could reach that session before the wrong ID ended it. `launch_with_options`
  already refused this, but a host's own launch never went through it.
  [Launch & lifecycle](docs/rpc-and-native-adapters.md#launch--lifecycle-claudesession)
- **On Windows, a direct launch that fails to start no longer logs or returns its
  arguments.** portable-pty did both, without opt-in. Direct launches now use the crate's
  own ConPTY code, with the same program search, quoting and environment. An invalid
  `PATHEXT` entry, such as one with a path separator, is now skipped instead of causing a
  panic. A NUL in the command or environment is now refused, and an app's own `conpty.dll`
  is used only from the app's folder or System32. Shell sessions, which have no arguments
  on Windows, still use portable-pty. This adds `anyhow` as a direct dependency on Windows,
  where portable-pty already needed it. **The new code has been compiled and linted for
  Windows, but hasn't been run there.**
- Probes no longer leave threads and open pipes behind when they time out because another
  process keeps their output open. That process can't write to the output afterwards: on
  Unix, it gets `SIGPIPE` or an error. Program lookups work the same way. The Windows
  version hasn't been run.
- `resolve::find_on_path` and `find_in_path_os` now find an absolute launcher even if
  `PATH` is empty or unset. On Windows, `rpc::preflight` and `RpcChild::spawn` no longer
  return `NotFound` for one, such as a result from `find_program`.
- **On Windows, `rpc::preflight` and `RpcChild::spawn` now use the `PATHEXT` that the
  policy gives the child**, or Windows' default if it gets none, as `find_program` does.
  Before, they used the host's, so with both `agent.exe` and `agent.cmd` installed, a
  policy that changes their order could start the other launcher, and an absolute `.cmd`
  from `find_program` could be refused. `resolve::find_on_path` and `find_in_path_os`
  still use the host's. Grouped probes still do too, and report
  `ContextDiagnostic::HostPathExt`. Reports from a `ProbeTarget` check, which never
  searches, no longer have it. **This hasn't been run on Windows.**
- Codex, Pi and Cursor now add their own launch flags before a `--` in custom permission
  arguments. These are Codex's update check and trust settings, Pi's `--approve` and
  Cursor's `--trust`. Before, the CLI got them as operands, which could stop it from
  starting. Launches without a `--` keep their exact arguments.

## [0.3.1] — 2026-11-23

### Added

- `turns` adds a best-effort ("ambient") observation tier, `agent::turns::ambient`, for
  any `AgentTerminal`: shell or direct spawn, Unix and Windows, no lease, isolated root,
  version pin or launch budget. It provides **no writer exclusion and no attribution
  guarantee**; replies are what the CLI's own transcript says ended a turn.
  `AgentTerminal::attach_ambient_turns` uses the new `AgentProfile::ambient_turns` hook
  (default `None` for custom profiles) and
  `attach_ambient_turns_with` takes a host `AmbientSource`/`AmbientParser`. The pull
  `AmbientReceiver` reports `AmbientEvidence` per turn (explicit end, next record, quiet
  window, transcript end) and typed `AmbientStatus` waiting, active and closed states.
  Reading starts from now and survives rewrites, replacement and session switches. Byte,
  record, reply and queue bounds reuse `TurnOptions`; a full queue closes with
  `Overflow`. One worker per attachment, at most `ambient_worker_limit()` (default 64)
  per process, independent of the controlled tier. `AttachError::NoAmbientSource` is new.
  [Guide](docs/pty-ambient-turns.md)
- Built-in best-effort ambient sources: `ClaudeProfile`, `CodexProfile`, `PiProfile` and
  `CursorProfile` now return one from `AgentProfile::ambient_turns`, so
  `AgentTerminal::attach_ambient_turns` works for their terminals on the user's own
  configuration directory (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
  `PI_CODING_AGENT_SESSION_DIR`/`PI_CODING_AGENT_DIR`, `CURSOR_DATA_DIR`, else the home
  defaults) with no version pin. Claude and Codex end turns explicitly; Pi's ends are
  inferred (next prompt or quiet). Cursor reports successful ends **without text** by
  default, like the controlled tier; the new
  `CursorProfile::ambient_turns_with_unseparated_text` opts in to its text, which can mix
  reasoning with the answer. Lookups skip print, SDK, `exec`, app-server and subagent
  sessions, stay under the resolved root and are bounded per wake. Each profile's
  `compatibility()` declares the recorded fixtures it was tested against (Claude 2.1.296,
  Codex 0.154.0, Pi 0.85.1 and 1.5.2, Cursor 2026.10.01 and 2026.11.13-eacade1); no
  live check. [Guide](docs/pty-ambient-turns.md#built-in-sources)
- The ambient tier can poll a feed instead of tailing a file: `AmbientFeed` /
  `AmbientFeedReader` (one reader per agent launch, a two-second budget per poll),
  `AgentProfile::ambient_feed` (used by `attach_ambient_turns` when a profile has no
  transcript source), `AgentTerminal::attach_ambient_feed_with`, and
  `AmbientUnavailable::Feed(AmbientFeedUnavailable)` with typed reasons. The receiver,
  evidence, limits, worker budget and lifecycle are unchanged.
- OpenCode best-effort replies from its TUI's server. The new opt-in
  `AgentTerminal::spawn_with_ambient_feed` calls the new
  `AgentProfile::ambient_feed_launch` hook. OpenCode's adds `--port <free loopback port>
  --hostname 127.0.0.1` and a fresh 32-hex-digit `OPENCODE_SERVER_PASSWORD` from OS
  randomness. Ordinary spawns are unchanged. In a shell spawn every process the shell
  starts inherits the password.
  - The feed sends the password only on a connection whose server end it found held by
    the launched agent's process (`libproc` on macOS, `/proc` on Linux,
    `GetExtendedTcpTable` on Windows). A port squatter is sent nothing; an unprotected
    or refusing server ends the launch's feed.
  - Shapes follow OpenCode 1.18.21 as declared, tested only against a synthetic server;
    OpenCode 2.x is not covered.
  - `turns` now depends on `httparse`, `base64` and `getrandom` 0.4; Windows builds
    enable `windows-sys`'s `Win32_NetworkManagement_IpHelper`.
  - The OpenCode question client's HTTP code moved, unchanged, to a module both
    features share.
  [Guide](docs/pty-ambient-turns.md#opencode)
- `questions` gains best-effort question sources for the ambient tier, for a desktop host
  that runs the CLIs in the user's own shell and configuration on any platform.
  - `AgentTerminal::observe_ambient_transcript_questions(&AmbientReceiver)` relays the
    questions a transcript attachment shows (Claude `AskUserQuestion`, Codex Plan-mode
    `request_user_input`) through the existing question events, book, limits and answer
    keys, only while the terminal's screen shows the same question. A call counts only
    after a prompt the attachment read; copied history, rewrites, oversized lines, the
    receiver's stop or drop and a new launch withdraw it. Evidence is weaker than the
    controlled tier's: no writer exclusion, attribution or version pin; the on-screen
    dialog is what makes a relayed question this terminal's.
  - The new defaulted `AmbientParser::question` hook returns `AmbientQuestion::{Asked,
    Answered, Withdrawn}`; the built-in Claude and Codex sources implement it with the
    controlled tier's record parser, which now compiles on every platform.
  - `agent::questions::opencode::OpenCodeAmbientQuestions` is a `QuestionFeed` for an
    OpenCode TUI launched with `spawn_with_ambient_feed`: it lists and answers its own
    server's pending question requests with the ambient feed's endpoint, credentials and
    server-owner check (before every new connection, the answer's included). Pass the displayed root
    session ID to `OpenCodeAmbientQuestions::new(&term, session_id)` and stop observation
    before switching sessions. Both list and answer revalidation filter by that ID.
  - Tested offline on macOS arm64 against recorded transcripts, the fake agent's question
    dialog and a synthetic OpenCode-like server; no real CLI was observed, and Linux and
    Windows runtime behavior is unverified.
  [Guide](docs/agents-and-delivery.md#best-effort-ambient-questions)
- `turns`: `TurnReceiver` and `TranscriptReceiver` gain `recv_timeout` and
  `wait_status_change`, and with `tokio` the cancel-safe `recv` and `status_change`, so
  hosts no longer poll on a timer. `TurnRecvError` distinguishes a timeout from the gap
  or closure that ended observation. Publication, gaps, `stop()` and terminal teardown wake
  waiters at once. Lease revocation, child exit, launch changes and monitor loss are
  sampled by the worker's next 50 ms pass. `try_recv`, `status` and their checks are
  unchanged. [Guide](docs/agents-and-delivery.md#waiting-on-a-turn-receiver)
- `turns`: the best-effort `AmbientReceiver` gains the same waits, `recv_timeout` and
  `wait_status_change`, and with `tokio` the cancel-safe `recv` and `status_change`, so a
  host with many terminals needs no timer loop per receiver. The new
  `ambient::AmbientRecvError` has `Timeout` and `Closed(AmbientClosed)`; the controlled
  tier's `TurnRecvError` is not reused because ambient observation has no gap and keeps
  the turns queued before a close (other than `stop()`), which a receive returns before
  `Closed`. Publication, a published status change (a waiting reason or a feed's state
  included), a close, `stop()` and terminal teardown wake waiters at once; what the worker
  samples (launches, departures, child exit, monitor loss, new lines) at its next wake.
  `try_recv`, `status`, `stop`, the bounds and the worker are unchanged.
  [Guide](docs/pty-ambient-turns.md#waiting-instead-of-polling)
- Opt-in reset turn gate: a nonzero `Timing::reset_turn_wait` holds `reset()` and the
  reset step of `reset_and_send()` while the agent's activity is `Working`, bounded in
  total by that value, before the reset command is typed. A turn that outlasts the
  bound ends with the new `AbortReason::AgentWorking` (`agent_working`) and nothing
  typed. While waiting, the job reads the foreground every 250 ms. A departed agent
  is relaunched, another foreground program gives `ForegroundUnproven` and a recognized
  question gives `DialogBlocking`. Teardown and session end stop the wait at once.
  Activity is heuristic (a Braille title spinner or OSC 9;4 progress; among the built-in
  profiles only Codex has a recorded spinner): the gate makes a reset typed into a
  running turn less likely without proving the turn ended, and `reset_rejected` checks
  still apply. Tested offline with the scripted fake agent only.
  [Guide](docs/agents-and-delivery.md#waiting-for-a-running-turn-opt-in)
- `SendOptions::unreadable_composer` and `agent::UnreadableComposer` add an explicit,
  per-send opt-in for profiles that cannot read their composer. The built-in OpenCode
  and Cursor profiles are examples. The default `Refuse` keeps the current
  behavior: no Enter and `SubmitUnverified`. With `EnterOnce`, the profile must find no
  readable composer during the whole paste check. Fresh output after the paste must then
  go quiet. Delivery rechecks composer readability alongside questions and startup dialogs.
  An ordinary send that now finds a readable composer on the agent's screen ends with
  `SubmitUnverified` and withholds Enter. If the composer is still unreadable and the
  foreground check passes, delivery writes exactly one Enter without composer evidence.
  It never retries that Enter, even with `submit_retry_max`. The delivery ends
  with the new `AbortReason::UnverifiedEnter`
  (`unverified_enter`), never `Delivered`. A readable composer keeps the verified path.
  Without quiet output after the paste, the delivery still ends `SubmitUnverified` with
  no Enter. Do not resend `UnverifiedEnter` automatically, because the message may
  already have been submitted.
  [Guide](docs/agents-and-delivery.md#unreadable-composers-opt-in)
- `AgentTerminal::reset_with(UnreadableComposer)` applies the opt-in to `reset()`.
  `reset_and_send` applies the caller's `unreadable_composer` to both halves. After
  an unverified reset Enter, refusal checks still run. The follow-up is pasted only if
  fresh output settles after that Enter. Otherwise it is withheld with
  `SubmitUnverified`. A compound job with an unverified reset never reports
  `Delivered`. Its follow-up can still reach the old conversation.
- The opt-in has offline fake-agent coverage only. No live OpenCode or Cursor run
  establishes that the unverified Enter submits a message.

### Changed

- The built-in OpenCode profile maps an explicit PTY `ModelChoice` without an effort
  to `-m <id>` instead of returning `Error::Unsupported`. The TUI command has no effort
  option, so a choice with an effort is still refused with `Error::Unsupported`, never
  launched without it. Base arguments that already select a model return
  `Error::InvalidInput`. The flag is declared from a prior opencode 1.18.21 help
  listing that is not recorded in this repository; its compatibility record is a
  `Declaration`, and opencode 2.x is not covered. Hosts that relied on the refusal to
  hide a model picker for OpenCode now get a launch with the selected model.
- `Timing` has the new field `reset_turn_wait` (default `Duration::ZERO`, off: resets
  behave as in 0.3.0). Exhaustive `Timing` literals must add `reset_turn_wait:
  Duration::ZERO`; struct update syntax (`..Timing::default()`) inherits it.
- `SendOptions` has a new public field. Exhaustive `SendOptions` literals must add
  `unreadable_composer: UnreadableComposer::Refuse` to keep the previous behavior.
  `SendOptions::default()` and struct update syntax inherit that default.
  `AbortReason` is `#[non_exhaustive]`, so the new `UnverifiedEnter` variant does not
  break matches. Hosts that map reasons to their own states should still handle it
  explicitly. `DeliveryOutcome` is unchanged.

### Fixed

- Ambient OpenCode completions use assistant `parentID` and tool follow-up state;
  queued prompts and tool steps with `finish: "stop"` no longer publish narration as a
  final reply. Provider-executed tools and interrupted cleanup errors retain their
  completion exceptions.
- Ambient observation resumes from fresh positions when a suspended shell agent's
  identified process group regains the foreground, without requiring a relaunch.
- Terminal closure reconciles the latest launch before the final transcript lookup,
  recovering eligible replies from replacements that started and ended between polls,
  including when the terminal was dropped.

- An ambient transcript that shrinks during its initial scan uses the observed shorter EOF as its baseline, so later appends can report turns before the file regains its original size. OpenCode processes session lists, status maps and message parts incrementally within the existing response caps.
- Ambient transcript readers compare conversation prefixes across files. Independent sessions keep their replies when a later reply and end marker match. Sources can identify a replaceable session header with `AmbientSource::is_session_header`.
- A departing shell launch leaves transcripts created by its replacement to the new launch. Ambient attachment returns `NoLaunch` as soon as the PTY records child exit, even while the controller is waiting for EOF.
- The reset turn gate discards foreground evidence collected before a relaunch. OpenCode ambient feed launches that enable `--mini` return `InvalidInput` before spawning.
- Final ambient transcript reads check the captured file identity and revision. A replacement or a detected same-length rewrite after EOF capture reports `IncompleteDrain`. Repeated notifications during an empty turn-receiver pull now respect the original timeout.
- Cursor discards pending reply text and completion evidence after an unreadable turn record. OpenCode retries a session lookup when its response names a different session.

- OpenCode auto-compaction keeps intermediate tool steps, synthetic continuations and overflow replays within the original prompt.
- OpenCode retries a trailing reply when an idle notification precedes the status update and checks the latest message ID before publishing.
- Ambient transcript readers discard pending reply text when a rewrite loses its anchor. Codex and Pi reuse the decoded header across passes over the same file version.
- An expired reset turn wait skips the foreground and question poll and returns `AgentWorking` if the agent is still working.

- On macOS, OpenCode checks the accepted socket holder’s process group after matching its descriptor.
- Ambient readers distinguish repeated Cursor replies across history-preserving rewrites, follow Codex rollouts beyond the date discovery window, and drain a session selected between the final poll and exit.
- Ambient Claude question relay requires nonblank user prompt text. Ambient queue admission compacts reply strings from custom parsers and feeds before charging their retained capacity. Ambient question observers also discard spare capacity in validated question strings and vectors.

- Ambient observers withhold quiet and departure inference while a transcript line is incomplete. Claude drops the preceding reply when a newer non-meta assistant record lacks a content array. After overflow, the worker releases its slot without waiting for the next poll, and queued turns remain available.
- Cursor remembers observed unsuccessful ends across transcript rewrites, including when metadata replaces the end marker before the next prompt. Ambient readers capture an empty file’s baseline at discovery and report `IncompleteDrain` if an observed file disappears before departure completes.
- OpenCode reports `IncompleteDrain` when final fetch retries run out. Its question observer stops on a redirect, 404, or 410 from the initial probe, and Windows server-owner checks honor the deadline during socket and process enumeration.

- A relaunch after Enter now gives `SubmitUnverified` while an ordinary send is waiting for its receipt.
- Ambient transcript eviction retains the bytes preceding the consumed offset. A changed suffix on reopen moves the baseline to EOF. On exit, a final lookup can recover a first transcript created between polls.
- OpenCode final polls reuse verified connections and report `IncompleteDrain` when a pending request requires a new one. Completed turns remain available.
- Cursor’s opt-in ambient text retains an empty, truncated reply when the byte limit cuts off its first character.

- Ambient project lookups use filesystem directory identity. New transcript scans start at EOF when the bounded history cannot establish freshness.
- OpenCode verifies the trailing prompt against a current idle state and enforces the SSE record budget within each socket read. Final ambient feed pages share one deadline and report `IncompleteDrain` when pages remain.

- PTY sends and resets bind each pending Enter to the agent lifecycle recorded with the paste.
  A host relaunch before Enter withholds that key, including retries and the `EnterOnce` opt-in.
  A relaunch between a reset follow-up's final check and its paste also withholds the follow-up.
- Sends and standalone resets repeat their pre-paste checks if a host relaunch races
  the paste. After a paste, shell cleanup checks the launch before queueing Ctrl-C
  and before marking the agent gone.
- OpenCode's Windows socket-owner check verifies each parent using process handles and creation
  times. An unverifiable parent link leaves the connection unauthenticated.
- Pi keeps inferred replies tied to their originating record across metadata and forks. Pi and Cursor now account for tool calls beyond the retained content blocks.
- Codex and Pi discover symlinked transcripts by the target’s modification time and recheck transcript identity after replacement. Switching to a listed transcript preserves turns appended across a partial line.
- OpenCode returns completed turns in session order across polls, rejects feed launch plans containing `--` before spawn, and observes the owner-check deadline during macOS and Linux scans.
- The `turns`-only rustdoc build resolves the ambient receiver documentation with warnings denied.
- A readable composer in the final `EnterOnce` check aborts a reset with `SubmitUnverified` and withholds its follow-up.
- OpenCode requires completion evidence before publishing a message ID. On Linux, an inconclusive server-owner scan remains retryable.
- Ambient transcript readers drain through the observed EOF on departure and report `IncompleteDrain` on failure. Replayed prompts cannot authorize Claude or Codex questions, and an oversized line discards the pending reply candidate.
- Direct launches timestamp transcript lookups before child creation so early Claude session records stay eligible.
- The default-feature profile documentation builds with broken links denied.
- `UnreadableComposer::EnterOnce` checks the paste quiet interval on the final screen revision for both sends and resets.
- OpenCode authentication probes classify the response head and close the socket. An unauthenticated success or an authenticated 401 or 403 ends the turn feed for that launch, even when the response body stalls or exceeds the size limit.
- A transcript rewrite during the initial baseline scan now resumes from the rewritten EOF. Ambient readers enforce the attachment’s item and byte limits from reply staging through dequeue.
- Controlled turn receivers release the pull lock before waking async consumers on dequeue or gap detection.
- Opt-in resets recheck activity under the terminal writer lock. A turn that resumes while the reset waits for another writer uses the reset’s remaining wait time.
- Ambient transcript readers reject special files. The per-launch directory scan counts every entry, and saved offsets stay bounded when transcripts are evicted.
- The OpenCode turn feed drops retry counts with evicted idle sessions. Its ambient question feed uses one three-second deadline to read the pending list and look up the bound session during polling or answer revalidation.
- Transcript rewrites can insert metadata before a reported end marker without publishing the completion twice.
- Claude, Codex and Pi distinguish an incomplete lookup with `AmbientUnavailable::ReadBudgetExceeded`. Codex and Pi charge buffered header read-ahead against the lookup budget.

## [0.3.0] — 2026-11-19

### Added

- `turns` adds isolated Codex, Pi and Cursor PTY transcript receivers on macOS arm64.
  Codex emits explicit finals and Pi labels inferred replies. Cursor handles in-place
  history rewrites, distinguishes inferred from explicit completion, and makes
  mixed assistant/reasoning text an explicit opt-in.
- Optional `questions` exposes interactive PTY question and close events, version-scoped
  Claude, Codex and Cursor observation, session-bound OpenCode question lists and replies, explicitly requested
  answer tickets and redraw, foreground and lifecycle checks at dispatch.
- The optional `turns` feature exposes final replies from a controlled, direct Claude
  Code 2.1.296 PTY on macOS arm64. Hosts enforce one writer per session and pass a
  revocable `ExclusiveClaudeRoot`. Attachments start at verified EOF, return bounded
  final text, and report gaps on loss of attribution or continuity. Admission checks
  the merged PTY environment and revalidates the leased directory immediately before
  spawn. The child addresses it by macOS volume and file ID. Host loggers can revoke
  the lease during launch preparation or after spawn. Peer readers can verify the
  initial session before a terminal’s first attachment and retry stale samples
  across independent session switches and peer closures. Reservations affect peer
  readers once process creation can begin. Peer checks account for directory aliases.
  Confirmed exit closes the child's receiver even before PTY EOF. Truncation checks
  start at first open, and a partial mode header keeps the same transcript pinned
  across polls.
  The Claude profile records writer-binding and final-text evidence separately.
  [Guide](docs/agents-and-delivery.md#claude-pty-final-replies)

- `AgentSpec::model` and `agent::ModelChoice` select a model and optional reasoning
  effort for profile-built PTY shell launches. Claude, Codex and Pi map the selection
  once for the lifetime of the shell. Custom profiles can implement
  `AgentProfile::model_args`. Spawn rejects an unsupported choice or a quoted
  command that exceeds the shell's line limit or the configured PTY write budget.
  Pi accepts equals-form extension flags alongside the built-in model and thinking options.
- The default `agent` feature checks `AgentProfile::question_dialog` before pasting,
  while waiting for the paste to appear, and before each Enter. A matching question
  stops delivery with `AbortReason::DialogBlocking` (`dialog_blocking`). Inspect the
  session before resending because a paste or an earlier Enter may have reached it.
  After a post-paste match, a shell that regained the terminal gets Ctrl-C and the
  outcome is `ShellOnly`. Other or unknown foreground owners give `ForegroundUnproven`.
  Profiles can match recorded layouts with `agent::detect::dialog_at_bottom`, which
  treats a bare composer prompt below the footer as the end of the question.
  The Claude, Codex, OpenCode and Cursor profiles now recognize their recorded
  question layouts by default. This includes Claude's answer review, Codex Plan
  selections and notes, OpenCode's question picker and Cursor's shell approval menu.
  The Cursor recording exercises its packaged renderer in isolation. Pi and custom
  profiles retain the default `false` predicate.
- `AgentProfile::reset_rejected` lets a PTY profile recognize a refusal after an
  explicit reset. The built-in Codex profile recognizes the busy-turn `/clear`
  diagnostic recorded with Codex CLI 0.169.0. A recognized refusal now gives
  `Aborted(ResetRejected)` (`reset_rejected`) even if the composer cleared.
  Both `reset()` and `reset_and_send()` check the response as fresh output settles.
  Ambiguous or unavailable reset evidence yields `SubmitUnverified`. Either reset
  outcome withholds the follow-up. Inspect the session before retrying an unverified
  reset because Enter may already have reached the CLI.

### Changed

- When upgrading from 0.2, exhaustive `AgentSpec` literals must add
  `model: None` to keep the previous launch behavior. `AgentSpec::new`,
  `AgentSpec::default` and struct update syntax inherit that default.

### Fixed

- Enabling `questions` alongside a native stdio adapter preserves literal JSON
  extension keys in provider events.
- Profile-built PTY launches use fish quoting when the resolved Unix shell is named
  `fish`, preserving literal backslashes and apostrophes in model IDs and other arguments.

## [0.2.0] — 2026-11-17

### Fixed

- MCP HTTP URLs now validate parsed host, port and IPv6 syntax before configuration
  rendering or child spawn. Malformed endpoints return `InvalidInput`; existing userinfo,
  whitespace and fragment restrictions remain. Parsing preserves valid URL text and does
  not resolve DNS or connect. The optional `tools` feature now includes the `url` parser.
- Pi MCP attachment validation also rejects bare `$NAME`, `$$` and `$!` forms in
  environment and header values, preventing native interpolation or escape decoding
  from changing literal values. Ordinary dollar signs remain supported.
- CLI attachments reject directories requiring PATH escaping, including semicolons on
  Windows: successful `join_paths` encoding is insufficient when EnvPolicy prepends the
  original directory verbatim. Existing generic EnvPolicy behavior is unchanged.

### Added

- Optional `tools` facade with `AgentTools`, `CliTool` and `McpServer`: application-owned
  commands on child PATH, explicit CLI discovery instructions, and per-run stdio/HTTP
  MCP configuration without global installation or configuration edits. Supports Codex,
  Claude, Pi's `registerMcpServer` extension API and ACP; OpenCode PTY and Cursor MCP
  attachments are explicitly unsupported. `AgentTerminal::spawn_with_tools` and prepared
  `RpcLaunch` values retain temporary configuration through process teardown.
- ACP new/load/resume includes attached MCP definitions; unadvertised HTTP capability
  is rejected before session admission. Existing unattached sessions keep empty MCP lists.
- Bounded validation, private Unix configuration permissions, redacted descriptor Debug,
  and explicit additive/exclusive policy (exclusive currently Claude only). The host still
  owns tool/server implementation, endpoint lifecycle and authorization. Offline macOS
  tests cover launch, configuration and cleanup; no new live vendor validation is claimed.

### Changed

- Enabling `tools` adds `tools: Option<ToolAttachment>` to `RpcLaunch` and `LaunchPlan`.
  Constructors default to `None`; full `RpcLaunch` struct literals need this field. Preserve it
  when forwarding a prepared launch. Existing defaults and permission policies are unchanged.

## [0.1.1] — 2026-11-17

### Changed

- Codex/ACP now refuse new requests and approval replies after observed input closure,
  without consuming approval tokens or admitting undeliverable controls. Native output
  continues draining with existing deadlines; input closure alone is not terminal.
- RPC stdin I/O failures now emit nonterminal `RpcEvent::StdinError { id, kind }`:
  pending receipts settle and further input is refused, while output continues toward
  `Exit`. Handle `StdinError` to observe input failures. Terminal `Error` still replaces
  `Exit`; exit codes remain available separately through `try_wait()`.
- Oversized stderr lines now produce a bounded drop marker and resume at the next
  line instead of stopping RPC. Oversized stdout and genuine read failures remain terminal.
- RPC stdin/stdout frame defaults increase from 1 to 8 MiB, pending stdin from 4 to
  32 MiB, and event capacity decreases from 64 to 8, preserving the 64 MiB raw queued
  stdout allowance (lossy UTF-8 can expand up to 3×, plus the reader frame). Codex and
  Claude frame defaults increase to 8 MiB, with pending/control/event byte budgets
  of 32 MiB and approval bytes of 16 MiB; item counts and ACP frame limits are unchanged.
  Hosts needing earlier bounds should set limits explicitly and review companion budgets.
- Added `RpcSpawnSpec::trace_stderr` (default `false`) for stderr-only logging. Full
  struct literals must add this field; prefer constructors and field assignment.
  Full `trace` still enables payload, argument and stderr logging; either stderr opt-in
  may expose sensitive diagnostics.
- Clarified async bridge capacity and disconnection contracts: PTY `Exit` does not end
  the stream; RPC terminal `Exit` or `Error` does. An unbounded source remains unbounded.
- An unavailable host working directory yields detailed probe readiness `Untested`
  with `WorkingDirectoryUnavailable`; the legacy false installation result is inconclusive.
  These changes have offline regression coverage, not new live vendor validation.

## [0.1.0] — 2026-11-16

The first release.

### Changed during publication hardening

- Documented the Windows ConPTY lifetime limitation: child completion can leave the
  output pipe open, so hosts must drain events and poll `Terminal::try_wait()` instead
  of relying only on `Event::Exit`, then explicitly tear down the session. Windows
  integration tests now check output, process status and cleanup separately; the
  natural-output-EOF event contract is unchanged.

- Corrected native test fixtures for Linux Bash startup and Windows ACP paths and
  PTY events, and synchronized delayed receipt displays and shell interrupt handling,
  preserving the delivery and process-lifecycle assertions.

- Fixed newer Rust CI builds for the HTTP crate with a scoped deprecation allowance,
  preserving Rust 1.85 support and runtime behavior.

- Added the public GitHub repository URL to package metadata and installation
  examples.

- Clarified that agent status snapshots do not fence queued state/activity events;
  hosts displaying current status should refresh the snapshot on those events.
  RPC preflight documentation now distinguishes Windows launcher lookup from Unix
  shell-time resolution and does not promise successful replacement startup.

- Made the async shell quickstart and example match output across chunk boundaries
  with bounded retained bytes and a finite deadline, use platform-specific commands,
  and perform asynchronous teardown on success and failure.

- Discard stale delivery-profile callback results when output or screen revisions
  change during evaluation. Delayed callbacks cannot turn an obsolete empty composer
  into verified submission or use stale paste/dialog evidence to permit Enter.

- Fixed the Unix and Windows `proc::output_with_timeout` PID-reuse race by retaining
  child ownership in the caller through the timeout/signalling decision. Pipe readers
  cannot reap the child, and known externally reaped Unix children are never signalled.
  Reader startup failures now return I/O errors with child cleanup. The timeout budget
  starts before spawning; unrepresentable timeouts return `InvalidInput` before launch.

- Marked Cursor support as work in progress, with authenticated `--force`
  startup/composer checks tracked as follow-up validation. Scoped verified native
  runtime support to macOS; Linux and Windows remain unverified implementation targets
  with native CI configured. Updated the release checklist to match this scope.

- Windows `proc::status_with_timeout` now rejects unrepresentable deadlines with
  `io::ErrorKind::InvalidInput` before spawning, instead of panicking after launch.
  The timeout budget now starts before the synchronous spawn call.
- Corrected examples to pair transcript screens with their recovery fences, drain
  ACP text through the matching prompt response, and require a successful Claude
  turn result before reporting success. Added offline example regressions; no new
  live compatibility claim. Timeout and disconnection before a result remain failures.

- Track and package the public user manual and permission validation evidence, keeping
  built-in compatibility artifact paths usable in clean checkouts and crate archives.
  Local `internal-docs` engineering notes are now ignored and excluded from packages;
  public documentation and release instructions no longer depend on them. Corrected
  manual recipes and added documentation boundary/link checks to the static gate.

- Added unpublished `agent-link-http` workspace presentation: authenticated loopback
  geometry/fence snapshots, bounded raw SSE and explicit reconnect/resync, optional
  bounded host-projected JSON, finite client/header/frame/write limits and no remote
  mutation or delivery inference. Added no-display atomic recovery metadata attachment
  so observer startup and geometry snapshots do not clone host screen strings.

- Added optional dependency-free `transcript` presentation projection with bounded active
  text, local message IDs/revisions, native origins, fenced heuristic screen views,
  explicit truncation/eviction/gaps and no inferred delivery or lifecycle outcomes.

- Added unpublished `agent-link-daemon` local Unix service/client above the supervisor,
  with authenticated bounded loopback IPC, independent native dispatch, exact durable
  receipt reconciliation, finite leases and reserved stop admissions. Runtime cleanup
  fences remain intact after crash and controlled shutdown; core defaults are unchanged.

- Approval workers now contain panic-payload destructor panics by closing the pool
  and settling tickets, rather than silently losing a fixed worker. Secondary panic
  payloads are exceptionally retained with a finite admitted-request count bound.

- Added opt-in `approvals` fixed callback workers for Codex, ACP and Claude. Queued
  and active requests share finite item/payload-byte budgets; callback deadlines,
  cancellation and shutdown settle authoritative tickets independently of hung Rust
  callbacks, whose workers and capacity stay charged. Delegation preserves the host
  token; panic/invalid decisions never auto-allow. Native reply tickets remain distinct
  from callback outcomes and tool execution. ACP original request metadata is now
  read through `Permission::request()` instead of a replaceable public field.


- Added optional `observers` transport-neutral bounded PTY fanout, with bounded history,
  per-viewer and aggregate byte/item budgets, finite viewers, atomic replay/live fences,
  explicit unavailable-history ranges, and independent slow-viewer disconnect reasons.
  Added `Terminal::attach_live_recovery` under that feature to avoid replay copying at
  startup. No network service, authentication, runtime or parser checkpoint is included.


- Added optional `acp` stable-v1 owned-stdio adapter: bounded requests/events, strict
  load/resume without fallback, text prompts, cooperative cancellation, single-use
  permission capabilities and conservative portable projections. Offline controlled
  and real-pipe tests provide subset evidence; no live provider claim or SDK/runtime
  dependency. Existing profile launch permission defaults remain unchanged.

- Added optional `claude` native stream-json sessions with persistent initialization,
  correlated interrupt controls, bounded raw/portable events, result snapshots, exact
  provider resume binding and revocable single-use approval tokens. Results never
  close stdin or imply idle/background-task completion. Offline synthetic evidence
  only; strict resume waits for provider identity and may be unavailable before input.


- Added the separate, unpublished `agent-link-supervisor` workspace crate: synchronized
  SQLite operation intent and retained SHA-256 ID/digest receipts; exclusive lifetime
  ownership locks and durable birth identities; strict session binding, explicit
  re-adoption and cleanup fences; exact-turn interrupt records with separate admission;
  finite persistence/lease budgets and stop independent of ordinary work. Applications
  provide worker hosting, IPC and the native runtime/evidence implementation. Unknown
  operations are never resent or evicted. Core dependencies, features and Drop behavior
  remain unchanged. Added offline crash/launcher tests and workspace static/MSRV gates;
  the coordination crate itself is not a daemon and makes no live compatibility claim.
  The separate local Codex daemon is described in its own entry above.
- Added optional supervisor `codex` owned-stdio runtime with strict session resume,
  exact ID/digest/runtime terminal correlation, bounded continuous event drain and
  independent stop. Added actual owned-child reap and dispatcher completion evidence;
  external reaping/errors remain unknown and process-tree quiescence is not claimed.

- Fixed a recovery-fence regression where blocked controller-event fanout could hide
  already-read PTY output from delivery checks. The reader now announces each chunk
  before waiting for publication; rendering and log commit remain atomic for recovery.
  Old screen observations are invalid while announced output is pending.

- Added opt-in `Terminal::attach_recovery` with session-bound byte cursors, typed
  cross-session/future-cursor refusals, retained ranges, explicit loss metadata, current
  geometry and a display snapshot pinned to the replay/live boundary. Session IDs are
  process-local generations; displays are not parser checkpoints. Added `Replay::FileRange`
  for bounded file segments; failed logs now retain their path lock until teardown so
  another session cannot erase a recoverable prefix. Existing raw events, `attach` and
  receiver backpressure remain unchanged. Remote observer adapters remain deferred.

- Fixed `login_shell_argv` to preserve the selected `sh` program while using `-c`.
  Probes and RPC launches now honor custom `sh` paths instead of substituting `/bin/sh`;
  missing overrides fail to spawn. Probe reports name the program actually attempted.
  Callers that relied on the old substitution should explicitly select `/bin/sh`.

- Fixed Windows probe resolution to skip empty PATH segments consistently with RPC,
  avoiding implicit workspace-local launcher selection. Shared Windows suffix expansion
  now examines only the filename, so extensionless paths under dotted parent directories
  (including `..`) resolve correctly.

- Added operation-scoped `AgentProfile::compatibility()` metadata and Codex protocol
  provenance, separating declarations, synthetic fixtures, captured terminals and live
  checks. Added `probe_agents_detailed` with explicit cwd/direct mode, executable paths,
  bounded version output and typed command/readiness diagnostics. Existing `ProbeResult`
  remains unchanged. Both probe APIs now apply the full environment policy, including
  config-directory values and `inherit: false`; callers relying on the previous ignored
  values must adjust their policy. Capture drains excess output after 8 KiB per stream;
  truncated or invalid UTF-8 login output remains unknown. Login-shell startup files may
  override context and Windows PATHEXT resolution still uses the host's setting. No
  version allowlist or new live compatibility claim was added.

- Fixed Codex usage retention across interleaved turns: an observed active turn's
  sample survives late other-turn updates, and reobserving the same latest terminal
  outcome preserves its matching usage. Retention stays bounded to the latest root,
  active-turn and latest-terminal samples, without a per-turn history.

- Added the versioned `portable::EventV1` host projection to Codex events, preserving
  provider/session/turn/item/request identity and transport generation/order. Text deltas,
  replacements and explicit phases stay separate from tool lifecycle, usage and turn
  completion; unknown messages retain their native method/envelope. `CodexOptions` and
  `spawn_with_options` allow native event/usage envelopes to be omitted, retaining them
  by default. Event and approval byte budgets now include extracted origin/projection
  strings and attached capability data, so tight budgets can reach overload earlier.
  `Snapshot::last_usage`, `TurnOutcome::context` and matching `TurnOutcome::usage` commit
  before publication. Approval tokens expose immutable origin, native details, deadlines
  and supported offered choices without installing host callbacks. Pre-release callers
  must handle `CodexEvent::native` as `Option<Arc<Value>>` and new snapshot/outcome fields;
  `CodexEvent` is now non-exhaustive. Payload logging still requires explicit trace opt-in.
  Synthetic fixtures and subprocess tests cover this projection; no new live CLI claim.

- Added optional `codex` owned-stdio app-server pilot with a shared bounded lifecycle:
  generation-scoped request tickets, absolute deadlines, one native thread per
  connection, start/resume, text turns, explicit steering/interruption and command/file
  approvals. Native events/results retain identities and unknown fields. Host event
  saturation terminates explicitly; sticky failure and tickets remain readable. Control
  writes have reserved admission. Default launch policy remains unattended. The only
  added optional runtime dependency is `serde_json`; Rust 1.85 remains supported.
  ACP/Claude, sockets, reconnect and durable recovery remain outside this pilot.
  Synthetic protocol and real-pipe tests do not claim live Codex interoperability.
  Replayed command/file approvals preserve active-turn identity even when resume omits
  an `inProgress` turn: starts remain blocked, exact-turn controls remain available
  after resume, and resolving an approval does not falsely mark the turn idle.

- Fixed Codex close racing response or shutdown publication: tickets remain available
  for synchronous settlement, preserving observed native results/errors and keeping
  wakeups outside the controller lock. Terminal turn results now invalidate pending
  approvals just like notifications, preventing stale replies and spurious expiry.

- Codex resume now refuses `excludeTurns: true` and non-boolean values before admission,
  so metadata-only responses cannot bypass `turn_start`'s busy guard. Callers must omit
  `excludeTurns` or set it to `false`.
  Explicit activity without a turn ID now remains busy after resume completion,
  including before approval replay; exact-turn controls wait for an observed ID.

- Delayed Codex resume responses with empty or omitted turn history no longer restore
  busy after replay has identified and completed the active turn. Unrelated completions
  still cannot clear unidentified activity. Oversized or excessively nested request
  JSON is structurally rejected before controller locking, keeping its destruction
  independent of shutdown and ticket settlement.

- Expired Codex approval tokens now consistently return `StaleApproval`, even when
  `respond` detects expiry before maintenance. Terminal `ApprovalExpired` behavior
  is preserved; valid decisions are no longer mislabeled `InvalidDecision`.

- Codex now forwards subagent and other non-root notifications through its bounded
  event stream instead of terminating the connection. Only correlated start results
  or explicit resume admission select the root; child events cannot alter its snapshot
  or approvals. Hosts must route native events by thread ID. Non-root approval requests
  receive -32601 without a host token; child-thread control remains unsupported.

- Codex write-receipt failures and sends refused with `Closed` now stop dispatch and
  drain preceding native frames through the ordered transport terminal event, retaining
  on-time responses and terminal-turn evidence. Absolute deadlines and event limits
  remain enforced. Receipt failures use `Eof`, `Transport` or deadline outcomes;
  `WriteFailed` covers other transport admission failures.

- Added RPC tracked writes with bounded receipts and absolute queue/write/flush
  deadlines, optional strict stdout UTF-8 validation, and ordered stdin half-close.
  Partial or failed writes invalidate input; receipts settle independently of blocked
  pipes and event consumers. `send_line()` and lossy decoding remain the defaults.
  `RpcSpawnSpec` struct literals must add `stdout_utf8` (constructors are unchanged).
  A deadline worker starts lazily on the first tracked admission; startup failure
  returns `Error::Spawn` without accepting input. Late stdin failures after stdout
  EOF preserve the pending `Exit` and its stderr tail.
  `RpcUtf8Mode` is non-exhaustive; unknown write outcomes must be treated like
  `PossiblyWritten`, without automatic resend. Closed input consistently returns
  `Closed` before validation errors. Flush completion is timed before lock contention,
  deadline monitoring avoids writer-only wakeups, and strict UTF-8 decoding validates
  each frame once.

- Renamed the standalone crate from `agent-pty` to `agent-link` before its first release
  to reflect both PTY and structured stdio support. Rust imports now use `agent_link`;
  tracing uses `AGENT_LINK_TRACE`, and the test helper is `agent-link-fake-agent`.

- Reorganized the source archive into a standalone Cargo project with an MIT license,
  explicit package contents, contributor/release guides and a native platform CI matrix.
  Fixture executables now require the development-only `test-support` feature.
- Unified profile launch permissions: PTY and RPC default to YOLO/unattended mode.
  `Permissions::AgentDefault` explicitly preserves CLI policy; `Custom` supplies
  replacement flags and environment values. Pre-release integrations that relied on
  the previous PTY default must select `AgentDefault` explicitly.
- Added `RpcLaunchOptions` and fallible `AgentProfile::rpc_launch_with_options`;
  unsupported profiles refuse policy selection instead of silently ignoring it.
  `rpc_launch(resume, probe)` remains the unattended convenience call. Existing custom
  profiles must implement the new method to accept explicit options. The options struct
  is `#[non_exhaustive]`; build it with `default()` and the `with_resume`, `with_probe`
  and `with_permissions` methods.
- Codex RPC now sets `approval_policy="never"` and `sandbox_mode="danger-full-access"`.
  Claude's exported `CLAUDE_RPC_FLAGS` now contains transport flags only; the profile
  applies permission flags separately. OpenCode's unattended env default is now
  `{"*":"allow"}`, with the former external-directory workaround available explicitly as
  `OPENCODE_EXTERNAL_DIRECTORY_WORKAROUND`. Cursor unattended launches use `--force`.
- Added explicit `RpcLaunch::env` overrides with the same precedence as PTY launch
  environments. Hosts constructing `RpcLaunch` with struct literals must add `env` (or
  use `RpcLaunch::new`). Environment values stay redacted from `Debug` output.
- Verified the main `codex app-server -c ...` path with isolated live `config/read`
  checks on 0.169.0, and OpenCode's wildcard default with real subagent external-file
  reads on 1.18.25 using a local scripted model peer. Added reproducible live checks
  and a Cursor 2026.11.13 `--force` login fixture. Cursor remains work in progress:
  authenticated composer validation is follow-up work before removing that label,
  not a publication gate. No verified-submission support is added.
- Folder pre-trust and automatic dialog steering require explicit opt-in. Unknown
  foreground ownership refuses delivery instead of treating an armed launch as proof
  of ownership.
- Submitted delivery now requires observed paste text followed by a readable composer
  transition after Enter. Background output, silence and unknown composer states cannot
  confirm submission. Automatic Enter retries are disabled by default; explicit retry
  configuration can cause duplicate submission when a CLI redraws late.
- Teardown resolves admitted tickets even when an event consumer or a host callback is
  blocked. Final delivery events during teardown are best effort; tickets are authoritative.
- Moved custom profile classification outside the controller lock, with screen revision
  checks before accepting results. A bounded internal monitor disables automation on
  overflow while preserving raw terminal output and authoritative ticket outcomes.
- PTY teardown recognizes an externally reaped child and avoids signaling that known
  stale PID. Hosts must still coordinate external reapers with session teardown.
- Added configurable PTY input and agent-job admission limits. Active writes and
  unpublished completions retain capacity. Rejected agent admissions resolve tickets
  immediately without queuing events or starting the agent; monitor wakes are coalesced.
- Added bounded RPC framing, stdin admission and output queues, with typed transport
  errors. RPC payloads, command arguments and stderr enter logs only with `trace: true`.

### Added

Modules (feature in brackets; `screen` and `agent` are on by default):

- `pty`: `Terminal` runs a shell (`SpawnMode::Shell`, the user's login shell by default) or a
  program (`SpawnMode::Direct`) on a PTY from a `SpawnSpec` — `write` (non-blocking, in call
  order), `resize`, `interrupt`, `foreground` (`Foreground`: an `owner` —
  `ForegroundOwner::{Shell, Agent, Unknown}` — and a `confidence` — `Confidence::Exact` on
  unix, `Heuristic` on Windows), `subscribe`, `attach` (a `Replay` of the session log, no
  gap and no overlap), `try_wait` (`ExitInfo`), `kill`; with `screen` also `screen` and
  `repaint_stream`. `Event`, `ProgressState`, `SessionId`, `PtySize`, `ScreenConfig`,
  `SessionLogConfig` (`Off`, `Memory`, `File`), `SessionRegistry`, `forward_to`.
- `env`: `EnvPolicy` (`set`, `remove`, `path_prepend`, `inherit`; `effective_path`, `apply`),
  `EnvTarget` for `std::process::Command` and portable-pty's `CommandBuilder`, `prepend_path`.
- `shell`: `login_shell`, `shell_base`, `login_shell_argv`, `ShellSpec`.
- `identity`: `TerminalIdentity` (`Honest`, `Impersonate(KnownTerminal)`, `Custom`).
- `resolve`: `find_on_path`, `find_in_path_os`, `DEFAULT_PATHEXT`, `LAUNCHABLE_EXTS`.
- `proc`: `kill_tree`, `system32_program`, `output_with_timeout`; on Windows also
  `kill_process_tree`, `no_console_window`, `status_with_timeout`.
- `error`: `Error`, `Result`.
- `screen` [`screen`]: `ScreenModel`, `Vt100Model` (a `vt100` panic is contained: the model
  restarts blank and reports it), `ScreenSnapshot`, `TapSignal`, `PromptMark`, `normalize`,
  `ScreenText`.
- `agent` [`agent`]: `AgentTerminal` (`spawn`, `launch`, `send`, `reset`, `reset_and_send`,
  `confirm`, `interrupt`, `state`, `blocking`, `activity`, `status`, `terminal`),
  `AgentSpec`, `AgentState`, `Activity`, `Timing`; delivery: `SendOptions`, `ShellFallback`,
  `Revalidate`, `Ticket`, `TicketId`, `DeliveryOutcome`, `AbortReason`; profiles:
  `AgentProfile`, `Dialog`, `DialogKind`, `TrustKey`, `ScreenState`, `SignalHints`, `Unlock`,
  `LoginCheck`, `RpcLaunch`, `ProfileRegistry`, `profiles` (claude, codex, pi, opencode,
  cursor), `detect` (helpers for a host's own profile); launch: `Permissions`, `PreTrust`,
  `TrustPolicy`, `ForegroundPolicy`, `LaunchPlan`, `ShellKind`.
- `rpc` [`rpc`]: `RpcChild` (`spawn`, `id`, `pid`, `send_line`, `try_wait`, `kill`),
  `RpcSpawnSpec`, `RpcEvent`, `preflight`, `forward_rpc`, `frame_line`.
- `probe` [`probe`]: `probe_agents`, `ProbeResult`, `classify_login`.
- `async_api` [`tokio`; Tokio's `sync` and `rt` only]: `EventStream<E = Event>` (`new`,
  `next`, `poll_next`; re-exported at the root), `Terminal::events_stream`,
  `Ticket::outcome`, `AgentTerminal::send_async`, `kill_async` on `Terminal`,
  `AgentTerminal` and `RpcChild`.
- Examples: `bare_shell`, `agent_send` and `rpc_child` (quoted in the README), `capture`
  (records a CLI's PTY session as a test fixture).

Behavior contracts and integration guidance are documented in the README and
[user manual](docs/README.md). In particular, screen verification is
terminal evidence rather than a protocol acknowledgement; applications requiring
correlated requests and completion should use a vendor's structured protocol.

### Known limitations

- Windows runtime support remains unverified; native CI is configured and foreground
  answers are heuristic. ConPTY can retain output after child completion; see the
  [process-completion guidance](docs/pty-and-screen.md#events-and-receiver-backpressure).
- macOS: `openpty` called from several threads at the same moment can fail
  (`openpty: … Unknown error: -6`); serialise concurrent spawns or retry.
- Profiles match screen text: a reworded CLI release needs a profile update. OpenCode and
  Cursor pending-composer layouts remain unmeasured and may return `SubmitUnverified`.
  Recorded fixture versions are not a claim of fresh live CLI validation.
