# Interactive Agents (`AgentTerminal`), Profiles & Verified Delivery

This chapter covers driving interactive agent CLIs in a PTY using the `agent` feature (enabled by default).

**Prev:** [PTY & Screen](pty-and-screen.md) · **Next:** [Permissions & Probes](permissions-and-probes.md)

---

## `AgentTerminal` Overview

`AgentTerminal` wraps a `Terminal` (forcing `ScreenConfig::enabled = true`) and adds two internal threads (`agent-link-monitor-<id>` and `agent-link-jobs-<id>`):

- **Startup gate:** launches the agent in the shell (or monitors a `SpawnMode::Direct` child immediately), steers recognized startup dialogs (when opted in), emits `Event::AgentState`, and sets `blocking()` while your host UI should mask interactive input.
- **Activity tracker:** follows OSC 0/2 Braille title spinners and OSC 9;4 progress reports and emits `Event::Activity` (`Working`, `Idle`, `Unknown`). Activity is a heuristic and never gates `send()`; only a reset can opt into waiting on it ([turn gate](#waiting-for-a-running-turn-opt-in)).
- **Serialized delivery queue:** delivers `send()`, `reset()`, and `reset_and_send()` calls one at a time in FIFO order with bracketed paste and screen-verified Enter submission.

### Spawning and Launching

```rust
use agent_link::agent::{AgentSpec, AgentTerminal, ProfileRegistry};
use agent_link::{PtySize, SpawnSpec};

let profile = ProfileRegistry::builtin().get("codex").unwrap();
let spec = SpawnSpec::shell(std::env::current_dir()?, PtySize { rows: 40, cols: 120 });
let agent = AgentSpec::new(profile); // Defaults: Permissions::Unattended, TrustPolicy::default()

let (term, events) = AgentTerminal::spawn(spec, agent)?;
term.launch()?; // Types the launch command into the shell and arms the startup gate
```

If `AgentSpec::profile` is `None` (`AgentSpec::default()`), `AgentTerminal` runs a bare shell with no launch, no startup gate, and no agent/activity events (`state()` remains `AgentState::ShellOnly` until `Exited`).

For `SpawnMode::Direct` with a profile, the child itself *is* the agent: `spawn()` arms the startup gate immediately and `launch()` is a no-op. Note that `AgentSpec::permissions` does **not** rewrite host-supplied `Direct` arguments. To include the profile's policy, use [`DirectLaunchBuilder`](#direct-launches).

To select a model, set `agent.model = Some(ModelChoice::new("provider/model:tag"))`
before spawning a profile in a shell. Import `agent_link::agent::ModelChoice` and
chain `.with_effort("high")` to request an explicit effort argument. The CLI
interprets the model string itself. For example, Pi can infer its thinking level
from a `:high` suffix. [Pi 1.5.2 model resolver](https://github.com/earendil-works/pi/blob/b4afdddf44e059c67ccf5097e5317d913521b470/packages/coding-agent/src/core/model-resolver.ts)

With `model: None` (the default), the CLI gets the profile's ordinary launch
arguments. With an explicit choice, the order is permission and trust arguments,
model arguments, then tool arguments. Environment precedence is the same in both
cases. Explicit launch and delivery-triggered relaunch use the line prepared at spawn.
The resolved shell executable selects the quoting rules. On Unix, a shell named
`fish` uses fish quoting, which preserves literal backslashes and apostrophes.
Other Unix shell names use POSIX quoting. Windows uses `cmd.exe` quoting.

A choice in `AgentSpec::model` on a bare shell or Direct child returns
`Error::InvalidInput`. For a Direct child, use
[`DirectLaunchBuilder::with_model`](#direct-launches) instead. The same
error covers blank, control-bearing or flag-leading identifiers, words the selected
shell renderer cannot quote, an empty mapping, or a conflict with existing model
options. A standalone `--` in the base arguments is reserved as the end of options.
If the profile cannot map the model or the requested effort, spawn returns
`Error::Unsupported`. The mapped labels and their versioned sources are listed
under [PTY model and reasoning effort](#pty-model-and-reasoning-effort).

For an explicit choice, `Error::InputTooLarge` reports the byte count of the typed
launch, including quoting, clear-line keys and Enter, against
`SpawnSpec::input_limits.max_write_bytes`. If the write fits that budget, spawn
returns `Error::InvalidInput` when the quoted command before Enter exceeds the
shell line limit. Unix shells can read in canonical mode, so the check allows
4,095 UTF-8 bytes on Linux and Android, 1,023 on Apple platforms, or a conservative
254 on other POSIX targets. The cmd.exe limit is 8,191 UTF-16 code units.
[Linux canonical input](https://docs.kernel.org/driver-api/tty/n_tty.html) ·
[Darwin tty input limit](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/tty.h) ·
[POSIX terminal limits](https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/limits.h.html) ·
[cmd.exe command-line limit](https://learn.microsoft.com/en-us/troubleshoot/windows-client/shell-experience/command-line-string-limitation)

These checks run before spawning the shell. With tools, model validation precedes
tool configuration, and the final line must also fit. At launch time the write
still goes through normal PTY queue admission. Startup marker warnings for
selected launches omit screen rows, which can contain the echoed command.

---

### Direct launches

`DirectLaunchBuilder` builds the full command for a terminal that runs the agent without a
shell. It starts nothing. It begins with `profile.launch(...)`, and can add a program,
model, effort, extra arguments and [tools](application-tools.md):

```rust
use agent_link::agent::{AgentSpec, AgentTerminal, DirectLaunchBuilder, ModelChoice, TrustPolicy};
use agent_link::{PtySize, SpawnSpec};

let trust = TrustPolicy::unattended(); // only for a folder you mean to trust
let plan = DirectLaunchBuilder::new(profile.as_ref(), &cwd)
    .with_trust(trust)
    .with_launcher_override("/opt/claude/bin/claude")
    .with_model(ModelChoice::new("opus").with_effort("high"))
    .with_extra_args(["--add-dir", "/path/to/shared"])
    .build()?;

let mut spec = SpawnSpec::direct(&plan.program, &plan.args, &cwd, PtySize { rows: 40, cols: 120 });
plan.merge_env_into(&mut spec.env);
let mut agent = AgentSpec::new(profile);
agent.trust = trust;
let (terminal, events) = AgentTerminal::spawn(spec, agent)?;
// Keep `plan` until the agent exits.
```

- **The plan owns any temporary tool files, so keep it until the agent exits.** Don't
  attach the same tools again with `spawn_with_tools`.
- With `AgentTerminal`, give `AgentSpec` the same profile, permissions and trust, and leave
  its `model` unset. It applies the profile's variables again: `env` values replace tool
  variables with the same names, but `env_defaults` don't. For Antigravity, use
  `Terminal::spawn` instead.
- The order and checks are the same as for
  [RPC launches](rpc-and-native-adapters.md#choosing-the-program-model-and-extra-arguments),
  but the model arguments are the terminal ones below, and any profile can take a program
  and extra arguments. Cursor and Antigravity can't choose a model, and OpenCode can't
  choose an effort.
- An extra `--` is allowed only if nothing needs to follow it. It's refused if MCP tools
  add options, or if a `--` already ends the launch's own options. A `--` that is the value
  of one of the launch's own options doesn't end them, but MCP tools that add options
  after it return `Error::InvalidInput`.
- On Unix, no shell reads the arguments, so shell quoting rules and line limits don't
  apply, and line breaks are kept.
- **Windows runs `.cmd` and `.bat` files, such as npm's `claude.cmd`, through `cmd.exe`,
  and the terminal doesn't escape arguments for it.** Text after an `&` could run as
  another command. A program name, or an `.exe` path that doesn't exist, can also start
  one of these files. So unless the program is the full path of an existing `.exe`, the
  builder refuses control characters, `% ^ & | < > ! )` and an odd number of `"` in any
  one argument. It checks the program override, model, extra arguments and tool options,
  including MCP URLs. A `)` can end a block in a launcher such as pnpm's, and an unpaired
  `"` can expose text in later arguments. This also refuses harmless text such as `:)`.
  Codex passes its MCP settings as arguments, so stdio servers in
  `C:\Program Files (x86)` are refused too. It always refuses NUL on Windows. It doesn't
  check the profile's own arguments, custom permission arguments or commands
  that you build yourself. **The terminal finds and quotes programs the way portable-pty 0.9.0
  does. These rules come from that and from public npm and pnpm launcher templates, and
  haven't been run on Windows.** Test them there
  with both kinds of launcher before relying on them. Windows RPC launches use Rust's standard library, which
  escapes arguments for these files.
- **The `.exe` exception covers only the program that Windows starts.** Some `.exe` files
  are launchers that can start `cmd.exe` themselves, and the builder can't detect that. The
  file is checked only in `build()`. If it's later moved, for example by an update, Windows
  could start a `.cmd` file with the same name instead. **Build a new plan for each start
  and use it straight away.** That makes this less likely, but can't rule it out.
- `Debug` for the builder hides the model and extra arguments. **The finished `LaunchPlan`
  shows every argument, so don't show or log it if one may be private.** If a direct
  launch fails to start, the `Error::Spawn` and the log entries don't include its
  arguments. On Windows, direct launches therefore use the crate's own ConPTY code,
  because portable-pty logs them. **That code has been compiled and linted for Windows,
  but hasn't been run there.**

## Agent State, `blocking`, and `Activity`

Read current state at any time without blocking on I/O:
- `term.state() -> AgentState`:
  - `ShellOnly`: no agent running yet, no profile, or the agent exited back to the shell.
  - `Starting`: launched; waiting for startup output to settle.
  - `TrustPrompt`: a startup dialog is on screen (being steered, or waiting for user input). Never transitions to `Ready` while visible. A dialog that [the profile leaves to the user](#leaving-a-startup-dialog-to-the-user) can also be found only in the raw output.
  - `Ready`: startup gate settled, through composer recognition or its timed fallback; delivery still checks readiness and ownership before input.
  - `Exited`: PTY session ended.
- `term.blocking() -> bool`: `true` during startup settle and automated dialog steering; lifted once startup settles (including if a `TrustPrompt` is left for the user to answer), on monitor overflow/failure, or on teardown.
- `term.activity() -> Activity`: `Working`, `Idle`, or `Unknown`.
- `term.status() -> (AgentState, bool, Activity)`: reads all three atomically under one lock.

### Leaving a startup dialog to the user

`TrustPolicy::steer_dialogs` covers every startup dialog. To have the user answer one kind
while the others are still answered, use a profile whose `leaves_dialog_to_user(kind)` is
`true` for that kind. For example, a host may not want to trust the user's home folder by
itself, but still want Claude's bypass-permissions warning to be accepted there:

```rust
use agent_link::agent::{AgentSpec, PreTrust, ProfileRegistry, TrustPolicy};

let claude = ProfileRegistry::builtin().get("claude").unwrap();
let profile = claude.leaving_trust_to_user().expect("Claude has this copy");
let mut agent = AgentSpec::new(profile);
// Steering on, but no trust flags.
agent.trust = TrustPolicy { pre_trust: PreTrust::Off, steer_dialogs: true };
```

`leaving_trust_to_user()` returns a copy of the profile that leaves only
`DialogKind::Trust` to the user, or `None` if it has no such copy. **Of the built-ins, only
Claude has one.** It still accepts the warning if the original profile does, so
`ClaudeProfile::accepting_bypass_warning(false)` still leaves both to the user. Without a
copy, turn steering off instead. **If your own profile wraps the copy, it must pass
`leaves_dialog_to_user` on.** Otherwise, the default `false` applies, and the trust dialog
gets automatic keys.

With steering on:

- The dialog never gets an automatic key, whatever key the profile suggests, and even if
  its selection can't be read. If `leaves_dialog_to_user` panics, no key is sent, and
  readiness falls back to the timers, as after any other profile panic.
- The agent isn't ready while the gate knows that the dialog is open, even after
  `trust_watch` ends. `blocking()` still ends at its normal time, so the user can answer.
  **There are two exceptions.** After a profile panic, the timers can make the agent ready
  while the dialog is still open. They also can if it was on the screen but can't be read
  there any more, for example because the terminal is now very small. The gate then treats
  it as over.
- When the dialog is over, `trust_watch` and all key limits start again, however long it
  took. A dialog that follows within the new `trust_watch` is answered as usual. If
  nothing follows, a blank screen is ready only when the new `trust_watch` ends. The normal
  composer makes it ready at once. A dialog that was answered earlier no longer counts.
- A dialog on the screen is over when it leaves the screen. **One found only in the raw
  output stays open until the composer or a different dialog appears, or the agent
  exits,** because nothing else shows that it's gone. If neither is recognised, the agent
  never becomes ready. Right after readiness, only the screen is checked, as for other dialogs.
- Once a dialog is over, its old output doesn't count as a new dialog or hide a newer one,
  even if both are in the same output. A newer dialog of another kind can start to arrive
  while this one is still on the screen, even in several parts. It's answered once this one
  is gone. Two cases that rely only on raw output aren't covered:
  - **A newer dialog can be missed** if this one is drawn again after the newer one's first
    part, or if that part no longer fits in `startup_buffer_chars`. If the screen never
    shows the newer dialog either, it isn't answered, and the agent can become ready with
    it open.
  - **An older dialog of another kind can look newer, and get a key once this one is
    gone.** The gate can't tell their order if this one can be read only on the screen, and
    the older one's output is read after the last check that didn't show this one on the
    screen. Output that was already on that check's screen is never affected. This doesn't
    affect Claude's copy, because its warning comes after its trust dialog.

With steering off, the profile isn't asked, and every dialog is left to the user as before.
**This has been tested only with a fake clock, recorded Claude 2.1.293 screens and a
scripted agent, not with a real Claude.**

Changes arrive as `Event::AgentState { id, state, blocking }` and `Event::Activity { id, state }` on all receivers (`AgentTerminal` registers its monitor receiver last, so host receivers always receive the triggering PTY output before the controller's state transition).

`status()` does not synchronize with event receivers. Events received after a snapshot
may describe older transitions that were queued or awaiting publication. To display
current status, subscribe before the initial snapshot, then use state and activity
events as prompts to read `status()` again instead of applying their potentially older
values over the snapshot.

---

## Codex, Pi and Cursor PTY turns

Controlled direct launches support provider-specific transcript observations with a host-enforced isolated namespace per terminal. Codex exposes explicit final text. Pi marks inferred replies, and Cursor distinguishes explicit completion, next-prompt inference and sensitive mixed text. [Setup, limits and recorded evidence](pty-transcript-sources.md)

## Claude PTY final replies

Enable the off-by-default `turns` feature to read completed replies from a directly launched Claude Code **2.1.296** on **macOS arm64**. Each receiver belongs to one `AgentTerminal`. A host that forwards replies can keep its PTY event receiver for interactive display and wait on its turn receiver separately.

**Establish exclusive writer access first.** The host must control which processes can write inside the configuration root and ensure at most one writer per logical conversation, including sessions selected with interactive commands. For example, a host can control all launches in an isolated worker account and serialize admission to each session. A second same-account CLI can resume a live UUID and append replies that carry the original session's identifying fields. A randomly named directory, mode 0700, and an advisory lock cannot enforce exclusion on their own. [Recorded overlapping resume](../tests/fixtures/transcripts/claude-2.1.296/README.md)

1. Create an `agent::turns::ExclusiveClaudeRoot` for the existing isolated configuration directory and keep it alive while the guarantee holds. One lease can serve multiple terminals using distinct sessions.
2. Build a `SpawnSpec::direct` with the absolute path to the native executable named `claude` and a fresh, lowercase v4 UUID passed as `--session-id UUID`. Set `CLAUDE_CONFIG_DIR` to the leased directory, or make the effective `HOME/.claude` point there. Admission uses the child’s merged PTY environment, including custom terminal identity settings and any overrides or removals in the launch environment policy. Relative configuration overrides resolve from the canonical launch cwd. The child receives an explicit `CLAUDE_CONFIG_DIR` that names the directory by its macOS volume and file ID. Immediately before spawn, both the lease pathname and this ID-based path must resolve to the pinned directory. Use a local volume that supports lookup by file ID. The recorded project-name encoding supports ASCII cwd paths of at most 200 bytes. The launcher also accepts `--model MODEL`, `--tools ""`, `--strict-mcp-config`, and a `--settings` object containing only boolean `showTurnDuration`.
3. Call `AgentTerminal::spawn_with_claude_turns(spec, agent, &lease)` with the Claude profile, then `term.attach_claude_turns(TurnOptions::default())`. Ordinary spawns have no attachment. Wait for `TurnStatus::Active`, which includes the verified start offset, with `receiver.wait_status_change(TurnStatus::Waiting, timeout)`, or read `receiver.status()`. The first prompt can be part of skipped history when it creates the transcript.
4. Receive replies with `receiver.recv_timeout(timeout)` or the non-blocking `receiver.try_recv()`. Each `TurnReply` contains the final assistant message's text blocks joined with blank lines, and a `truncated` flag. A typed human prompt, an assistant `end_turn`, and a `turn_duration` record delimit a reply. Repeated final text from distinct turns is delivered twice. Tool output, reasoning, partial or interrupted turns and API errors contribute no reply. A nonempty pull does bounded synchronous local filesystem and process I/O. See [waiting on a turn receiver](#waiting-on-a-turn-receiver).
5. On `TurnStatus::Gap(reason)`, discard any local partial turn. A gap stays visible. After a verified `/clear` or other session change, a fresh attachment takes a new EOF baseline. This can be the terminal’s first attachment if a peer reader previously verified its initial writer record. `AttachError::Busy` means the previous worker is still retiring or the process-wide capacity is in use. Revoke or drop the lease **before** relaxing writer exclusion. All receivers under it withhold queued text. A host logger can revoke the lease during launch preparation or after spawn. Revocation waits for admitted process creation to finish. PTYs already started keep running.

Use a trusted installation of the recorded CLI. The reader checks the executable path and the version in the writer record. It also samples the direct child's kernel birth identity, terminal ownership and pinned transcript. It checks each candidate's bytes before publication and checks a 64-byte cursor window again on a queued pull. When the mode header is incomplete, the reader keeps the first transcript open across polls and checks that its name still identifies that file. Truncation checks start at first open and include lengths sampled while the header is incomplete. A shrink below an observed length yields `TurnGap::Truncated`, including during attachment. A switch away and back between samples or a rewrite entirely outside the checked bytes may escape detection. The host's isolation must cover writers for the whole lease lifetime. Ambiguous, missing, replaced, malformed or oversized evidence can end observation with a typed gap.

When two readers sample a peer on opposite sides of a session switch, the reader with the stale sample retries once. If the retry confirms the peer switched between UUIDs distinct from the reader’s session, the reader keeps its queued replies. Launch preparation reserves a UUID. Peer readers start counting that reservation as a possible writer at final admission, immediately before process creation. An observed overlap or an admitted writer whose identity is still uncertain can invalidate readers that share its transcript directory. The reader compares directory identities and treats ASCII names that differ only by case as possible aliases until the directories exist. A peer that closes after its UUID was sampled triggers the same bounded retry. Independent queues survive, and an observed overlap still invalidates the affected readers. Confirmed exit of the observed child closes its receiver even before PTY EOF. Its terminal can remain open for replay while other readers continue. The retained terminal still occupies a launch reservation.

`TurnOptions` defaults to a 64 KiB read and verification budget per pass, 256 records per batch, 1 MiB per line, 256 KiB per reply and 16 queued replies totaling at most 1 MiB. The parser tracks up to 256 message IDs of at most 256 bytes each per turn and 256 content blocks per message. Each writer record is capped at 64 KiB. A full queue ends observation with `TurnGap::Overflow`. Each terminal admits one reader, and the process admits four controlled launches and four active or retiring workers. The external integration test runs the full public API against the pinned native binary and a loopback model peer. [Public API acceptance test](../tests/claude_transcript_live.rs) · [Recording and reproduction command](../tests/fixtures/transcripts/claude-2.1.296/README.md)

### Waiting on a turn receiver

`TurnReceiver` and `TranscriptReceiver` keep the pull model. Their waits block or await between pulls instead of polling on a timer:

- `recv_timeout(timeout)` returns `Ok` with the next observation, `Err(TurnRecvError::Gap(reason))` or `Err(TurnRecvError::Closed)` when observation ended, or `Err(TurnRecvError::Timeout)` while it is still waiting or active. Each observation passes the same checks as `try_recv`, and a gap or closure still discards queued output. A zero timeout makes one attempt.
- `wait_status_change(seen, timeout)` returns the current status once it differs from `seen` or is a final gap or closure, and `None` on timeout. Each validated batch advances the `Active` offset. It performs no filesystem I/O.
- With `tokio`, `recv().await` and `status_change(seen).await` are the async equivalents without a deadline. Wrap them in a timeout of your own. They occupy no thread and are cancel-safe: a dropped future has removed nothing.

Publication, a gap detected by the worker or by a pull, `stop()` and terminal teardown wake every waiting thread and task at once. Lease revocation, child exit, the end of PTY output, a launch change and monitor loss have no wakeup of their own. The worker samples them on its next pass, every 50 ms, and then wakes waiters. A blocking wait that reaches its timeout samples them as well. A Cursor observation withheld during a short rewrite is retried at the worker's next commit. Pulls on one receiver are serialized, so a waiter also waits for a concurrent pull's bounded checks, and the final pull can extend a call past its timeout. Any number of threads or tasks may wait; each observation reaches one of them.

The best-effort `agent::turns::ambient::AmbientReceiver` has the same four waits with the same names. Its `recv_timeout` returns `AmbientRecvError::Timeout` or `AmbientRecvError::Closed(reason)`. Ambient observation has no gap, and turns queued before a close other than `stop()` are still received first, so `Closed` comes only once they are gone. A waiting status such as `Unavailable` is not final. Publication, a published status change, a close, `stop()` and terminal teardown wake its waiters at once. Launches, departures, child exit, monitor loss and new transcript lines are noticed at the worker's next wake (`AmbientOptions::poll`, default 500 ms). A wait that reaches its timeout reports what the worker last published. [Waiting on an ambient receiver](pty-ambient-turns.md#waiting-instead-of-polling)

---

## PTY questions

Enable the optional `questions` feature, choose one source for the running `AgentTerminal` and continue draining its ordinary PTY event receiver.

- `observe_questions()` uses the profile’s screen parser. Its first observed frame establishes a baseline. Among the built-in profiles only Cursor decodes a question from the screen (`question_on_screen`): a newly drawn, complete shell approval includes the visible command, working directory and both action labels. Wrapped commands, shortened paths, partial redraws and menus that offer persistent permission changes stay at the terminal. It works for direct and shell-launched terminals alike. Claude and Codex recognize and answer their dialogs but take the question itself from a transcript; OpenCode's picker only blocks deliveries; Pi has none.
- `observe_transcript_questions(Arc<TurnReceiver>)` observes fresh Claude `AskUserQuestion` records in a verified direct PTY. Use `observe_provider_questions(&receiver)` with an isolated Codex PTY for Plan-mode `request_user_input`. Keep receiving final replies from its receiver. The reader must belong to this terminal. A call must follow an attributable fresh prompt. The currently displayed question must agree with its recorded prompt and all visible option labels. An unobservable tool call can still block ordinary delivery through `question_dialog`.
- `observe_feed_questions(Arc<dyn QuestionFeed>)` reads the current, ordered requests from a host-authenticated transport pinned to this PTY and provider conversation. A feed supplies up to 64 pending requests and rechecks the exact request and its dispatch guard before a mutation. A failed or partial poll withholds new decisions. Reattach the feed or transcript source when the agent or conversation resets.
- `observe_ambient_transcript_questions(&AmbientReceiver)` takes Claude and Codex questions from a [best-effort ambient attachment](#best-effort-ambient-questions) instead of a controlled receiver, for any spawn on any platform, and `OpenCodeAmbientQuestions` is a feed for an OpenCode TUI launched with `spawn_with_ambient_feed`. Their evidence is weaker; read that section before relying on them.
- Custom profiles can implement `question_on_screen`, `question_shown` and `answer_keys`. The default hooks withhold requests or return `Unsupported`. Callbacks run outside controller locks. A `KeyStep::when` predicate checks the exact selection, page or editor draft before its write.

`Event::Question` carries the terminal-local `QuestionId` and the complete ordered items. Keep the ID with the displayed form. Supply one `Answer::Choice`, `Choices` or `Text` per item to `term.answer_question(qid, answers)`. Indices start at zero. The synchronous call admits a job without waiting for child or network I/O. The repeatable `AnswerTicket` supports `try_result`, `wait(timeout)` and, with `tokio`, `result().await`. An `Ok(())` means the complete key sequence entered the PTY input queue or the bound server accepted the answer. Wait for the closing event to remove the form.

`Event::QuestionClosed` carries the same ID. `Host` means an accepted host answer preceded observed disappearance. `Desk` denotes a question that left its observed screen without a host answer. `Gone` covers loss of the source or foreground, observer stop, an uncertain mutation and a feed request withdrawn by an unknown actor. `stop_questions()` invalidates the open ID. Events at teardown are best effort. A callback can keep its detached thread until it returns. Disposal resolves outstanding tickets independently.

Answers share the delivery job and byte limits. Only one answer may be outstanding per terminal. A PTY answer sanitizes control characters, checks a quiet screen, verifies its foreground owner and checks the question again at each key. Literal text sent through a feed retains its original contents. Each of at most 64 key steps must fit the PTY write bound and its settle delay must be at most five seconds. If a partial write or network mutation could have been accepted, inspect the terminal after `Unconfirmed`. The library disables a second dispatch to that question ID.

A dialog can carry up to 16 items, 32 options per item, 8 KiB per field and 64 KiB overall. Provider IDs are limited to 128 bytes. The observer withholds oversized or ambiguous dialogs whole. Eight reserved event slots include queued and in-flight question publications. Screen disappearance must persist across samples for 300 ms. Screen changes, reattachment and launch changes fence callbacks. A proven foreground owner is required for both relay and mutation. Windows has no captured native question evidence. Debug formatting omits prompts, choices, provider IDs, command text, answer strings and key bytes.

Native recordings on macOS arm64 cover Claude Code 2.1.296 single-choice, multiple-choice, multiple-item review and a one-line text answer, and Codex 0.154.0 Plan-mode choices, multiple pages and one-line notes. Cursor 2026.11.13-eacade1’s packaged decision view and keyboard handler were exercised in a real PTY with instrumented callbacks. Its `y` selects “Run (once)” and `n` begins a request for alternative instructions. The fixture did not run the proposed command. [Question fixtures](../tests/fixtures/questions/README.md)

### OpenCode session-bound questions

For OpenCode 1.18.21, launch a TUI attached to a server that the host controls with `opencode attach URL --session ID --dir DIRECTORY`. Pass an already-connected TCP stream for that verified loopback server, the same absolute directory, session ID and Basic credentials to `agent::questions::opencode::OpenCodeQuestions::from_verified_stream`. Keep the feed in an `Arc` and pass a clone to `observe_feed_questions`. The host must control session changes from the keyboard and call `revoke()` before switching the TUI to another session or server.

The feed reads `GET /question` for that directory and filters by session. On an explicit answer it rechecks the full request and terminal authority and posts the selected labels or text to `/question/{id}/reply`. It uses one socket for its entire lifetime, with a three-second deadline and a 256 KiB response limit per exchange. An ambiguous POST closes the socket and resolves the answer as `Unconfirmed`. The native acceptance check observes the dialog, answers Blue and checks that the local model receives the tool result. [Recorded exchange and reproduction](../tests/fixtures/questions/opencode-1.18.21/README.md)

For best-effort OpenCode turn replies from a TUI the host launches itself, rather than one attached to a host server, see the [ambient OpenCode feed](pty-ambient-turns.md#opencode), and for its questions `OpenCodeAmbientQuestions` [below](#opencode-questions-from-the-tui-server).

### Best-effort ambient questions

On Windows, set `AgentSpec::foreground_policy` to `ForegroundPolicy::AcceptHeuristic` to
observe and answer PTY questions, including on direct launches. Windows provides
heuristic foreground evidence and the default `ExactOnly` requires exact evidence.

A desktop host that relays agent replies to chat channels runs the CLIs in the user's login shell, on the user's own configuration, on any platform. The controlled transcript sources above need a direct launch on macOS arm64 under an exclusive lease, and the session-bound OpenCode feed needs a server the host runs. The ambient sources relay and answer questions there, with weaker evidence.

```rust
use agent_link::agent::turns::ambient::AmbientOptions;

// Claude or Codex: the profile's ambient source, then its questions.
let replies = term.attach_ambient_turns(AmbientOptions::default())?;
term.observe_ambient_transcript_questions(&replies)?; // again after each launch
```

- **Source.** The attachment's parser tells what each new transcript line shows of a question (`AmbientParser::question`, `AmbientQuestion::{Asked, Answered, Withdrawn}`). The built-in Claude and Codex sources read the records with the controlled tier's own parser: Claude's `AskUserQuestion` `tool_use` until its `tool_result`, Codex's Plan-mode `request_user_input` `function_call` until its `function_call_output`. A call counts only in a turn whose prompt the attachment read (Claude user content with nonblank prompt text, Codex's `task_started`), so a call whose prompt was written before observation started is not relayed. The next prompt, the turn's end, an interruption and a record that cannot be read (malformed, secret or over 64 KiB) withdraw it. Pi and Cursor sources read no questions.
- **Screen agreement.** The question is relayed only while the currently displayed dialog agrees with the recorded prompt and all visible option labels (`question_dialog` and `question_shown`, as for the controlled sources). A dialog the transcript does not show, or a transcript question the screen does not show, is withheld. Before every answer key the job checks the dialog, the profile's `KeyStep::when` state and the foreground owner again, and the attachment must still show exactly this question.
- **What the worker keeps.** The question is what the attachment's worker last read of the transcript it follows, every `AmbientOptions::poll` (default 500 ms). Lines of copied history (a fork), a rewritten file read again, and a line over `line_bytes` withdraw it. A read that stopped on a partial line, a transcript that cannot be located or read, and a launch the worker has not read yet decide nothing (the open question stays as it was). No file is read again before an answer key.
- **Fencing.** Stopping or dropping the receiver closes the open question `Gone` and ends the source, as do a relaunch, the agent leaving and the terminal ending: like every non-screen source it belongs to one launch, so observe again after the next one. `observe_ambient_transcript_questions` returns `Error::InvalidInput` for a receiver of another terminal or one that closed, and `Error::Unsupported` for a feed attachment.
- **Weaker evidence.** The transcript is the user's own, of whatever CLI version is installed, with no writer exclusion, attribution, version pin or file-identity check. Another process of the same user can write a record the source reads. What makes a relayed question this terminal's is the on-screen dialog: a record is relayed only while that exact question is displayed, and the answer's keys go only to the PTY the host owns, while that dialog is shown. There is no per-event evidence label (`Event::Question`'s fields are fixed): the host chose the source, and only one source is active per terminal.
- **Claude caveat.** Claude Code 2.1.296 writes the `AskUserQuestion` call while its dialog is open only in some sessions; the predecessor crate saw it in `bypassPermissions` mode on a session's first turn, and otherwise the call arrived with its result. Then nothing is relayed, and the dialog still blocks deliveries through `question_dialog`.

#### OpenCode questions from the TUI server

```rust
use std::sync::Arc;
use agent_link::agent::questions::opencode::OpenCodeAmbientQuestions;

// session_id is the root session the host selected in this OpenCode TUI.
let feed = OpenCodeAmbientQuestions::new(&term, session_id)?;
term.observe_feed_questions(Arc::new(feed))?;
```

`OpenCodeAmbientQuestions` reads `GET /question` from the TUI's own server at the endpoint the spawn gave it, with the same credentials, bounded loopback client and owner check as the [ambient OpenCode feed](pty-ambient-turns.md#opencode). Before anything is written on a connection (the list's, a session lookup's and the one carrying an answer) the process holding its server end must be the launched agent's; another process ends the feed with nothing sent. The unauthenticated probe checks the response head for `401` and closes its socket. The authenticated list uses a separately verified connection. An unprotected server or refused credentials end the feed. A redirect, `404` or `410` on either the probe or the authenticated question list also ends polling for the launch. Requests carry no `directory` query: the TUI's server serves its own project.

Supply the ID of the root session displayed by the TUI. The host must keep the TUI on that session while observing, including keyboard-driven switches. Call `term.stop_questions()` before a switch and attach a new feed for the selected session. Polling and answer revalidation both select only requests with the supplied `sessionID`, even when another conversation has the only pending question on the server. On the first matching request, the feed checks `GET /session/{id}` for a root session and caches that result for the program.

Polling and answer revalidation each use one three-second deadline for the pending list and the bound session lookup. If revalidation times out, the feed sends no answer. A matching request and a successful foreground check allow it to post the selected labels or text to `/question/{id}/reply`. A reply of `true` means success, and `404` means `NotOpen`. Any other response or a failed POST gives `Unconfirmed` and closes the connection. The reply has a separate three-second I/O budget. Each response body is limited to 256 KiB. Routes and shapes follow OpenCode 1.18.21 and are tested only against a synthetic server. OpenCode 2.x is unverified.

#### Ambient question evidence

| What | Evidence |
| --- | --- |
| Claude 2.1.296 and Codex 0.154.0 question records (single, multiple-choice, multiple-item, Plan mode) | Recorded transcripts replayed in `agent::profiles::ambient` unit tests: the [ambient captures](../tests/fixtures/transcripts/ambient/README.md) and the controlled tier's [question records](../tests/fixtures/questions/README.md) |
| Fresh-prompt rule, copied history, rewrites, oversized lines, partial lines | `agent::turns::ambient` unit tests with a synthetic format |
| Relay only while screen and transcript agree, key answers, desk answers, stop and exit fencing, shell launches | `tests/ambient_questions.rs`: the fake agent's question dialog on real PTYs with temporary transcripts |
| OpenCode list, answer, explicit session binding, subagent exclusion, refused credentials, unprotected server, owner mismatch, ambiguous POST | `agent::questions::opencode` unit tests and `tests/ambient_questions.rs` against the synthetic OpenCode-like server (served by the launched fake agent) |
| Cursor's shell approval on a shell-launched terminal | `tests/pty_questions.rs` with a stand-in program replaying the recorded layout |

These results are native macOS arm64 only and offline. No real CLI was observed through the ambient question sources. Linux and Windows compile; their runtime behavior is unverified, and Windows has no captured native question evidence. On Windows a question is relayed and answered only while the foreground owner is proven, which a shell launch under the default `ForegroundPolicy::ExactOnly` never is.

Use the native adapter’s approval callback for structured stdio requests. [Native approvals](rpc-and-native-adapters.md#native-approval-callbacks-approvals)

## Verified Message Delivery (`send`, `SendOptions`, `Ticket`)

### `SendOptions`

```rust
pub struct SendOptions {
    pub submit: bool,              // default: false (paste only)
    pub strict: bool,              // default: false
    pub on_shell: ShellFallback,   // default: ShellFallback::PasteInert
    pub revalidate: Revalidate,    // default: Revalidate::None
    pub unreadable_composer: UnreadableComposer, // default: UnreadableComposer::Refuse
}
```

- **`submit: false` (default):** pastes sanitized text into the composer without pressing Enter.
- **`submit: true`:** pastes text, waits for the pasted text to appear on screen, writes Enter (`\r`), and verifies on screen that the composer transitioned out of holding the pasted text.
- **`strict: true`:** requires `ForegroundPolicy`-trusted proof that the crate-launched agent owns the terminal both at the commit point and after submit verification; forbids `ShellFallback::PasteInert`.
- **`on_shell`:** what happens if the shell stays in front after one automatic relaunch attempt:
  - `ShellFallback::PasteInert` *(default)*: places a **single-line** message onto the shell's input line *without* pressing Enter (`DeliveryOutcome::PastedUnsubmitted`). Falls back to `AbortReason::ShellOnly` for multi-line messages or `cmd.exe` with a profile.
  - `ShellFallback::Fail`: pastes nothing and aborts with `AbortReason::ShellOnly`.
- **`revalidate`:** commit-point check executed right after the pre-paste output lull (and before strict proofs/paste):
  - `Revalidate::None`
  - `Revalidate::Sync(Box<dyn Fn() -> bool + Send + Sync>)`: runs on the job thread; must not block on the terminal/agent; returning `false` or panicking aborts with `AbortReason::Revalidate`.
  - `Revalidate::Handshake { timeout }`: emits `Event::CommitPoint { id, ticket }` and waits up to `timeout` for `term.confirm(ticket_id, proceed)`.
- **`unreadable_composer`:** what a submit does when the profile cannot read its composer (`AgentProfile::pending_input` returns `None` on every current screen while the pasted text is checked). It has no effect while the profile can read the composer, even once in that window.
  - `UnreadableComposer::Refuse` *(default)*: no Enter; `AbortReason::SubmitUnverified`, with the text left in the composer.
  - `UnreadableComposer::EnterOnce`: **best effort, unverified.** See [Unreadable composers](#unreadable-composers-opt-in).

Enter verification ends at its per-Enter deadline even if new output keeps the monitor
behind the screen. A current, stable composer that still shows the text allows an
explicitly enabled retry. If fresh, stable evidence is unavailable at the deadline,
the ticket ends with `SubmitUnverified` and no retry. Hosts that previously relied on
extra time while output was backed up can increase `Timing::submit_verify_window`.
An in-flight profile callback runs synchronously on the job worker and must return
before that worker can finish verification.

An agent paste uses the launch that passed the readiness and foreground checks.
If the host relaunches before the writer accepts the paste, a send or standalone reset starts
those checks again, including host revalidation. A `reset_and_send` follow-up instead
ends with `SubmitUnverified` because its reset applied to the previous launch.
For a multi-line paste without submit, a relaunch during the post-paste foreground
check also gives `SubmitUnverified` and leaves the replacement launch in control.

### Unreadable composers (opt-in)

The built-in `opencode` and `cursor` profiles cannot read their composers, so a
submit to them never gets an Enter by default. `UnreadableComposer::EnterOnce` lets
a host accept one unverified Enter instead, for example a host that forwards chat
messages to such a CLI:

1. The paste check runs for its whole window (`Timing::submit_verify_window`) and
   finds no composer the profile can read. Stale observations and a panicking profile
   are not readings. One readable screen keeps the verified path.
2. Fresh output after the paste must go quiet for `paste_echo_quiet` (within
   `paste_echo_max`). No output after the paste, output that keeps coming, or a
   monitor that stays behind ends `SubmitUnverified` with no Enter.
3. Delivery checks for a question (`DialogBlocking`), a startup dialog, and a still-unreadable
   composer on the same screen. It revalidates that screen after checking foreground ownership,
   including the proof for a strict send. For sends and resets, a redraw restarts
   `paste_echo_quiet` on the replacement screen before Enter can be written. During
   the same launch, a shell that regained the foreground gets Ctrl-C and `ShellOnly`.
   If the agent owns the foreground, the first current readable composer in the final
   check ends a send or reset with `SubmitUnverified`. The reset and its follow-up stop there.
   Each Enter is tied to the agent launch recorded at paste time. If the host relaunches
   the agent during verification, even a quiet, ready replacement cannot authorize the
   pending Enter. The ticket reports `SubmitUnverified` and any reset follow-up is withheld.
4. Exactly one Enter is written and the delivery ends `Aborted(UnverifiedEnter)`
   (`"unverified_enter"`). It is never retried, even with `Timing::submit_retry_max > 0`,
   and never resent.

`UnverifiedEnter` is not `Delivered`. Output after a paste does not prove that the
paste reached the composer, and nothing checks what the Enter did. The agent may
not have read the paste, may have absorbed the Enter, or may have changed screens
between the checks and the write. Hosts can report it as "sent, unconfirmed". **Do
not resend it automatically:** a resend can submit the message twice.

Profile callbacks run outside the controller lock. Delivery discards their screen
verdicts if output or the screen revision changes during evaluation, then observes
again. Time spent in a delayed callback cannot make obsolete composer evidence
stable enough to verify submission. Receipt verification uses the launch that received
the paste. If the host relaunches after Enter and before the composer confirms submission,
the ticket reports `SubmitUnverified`, even when the replacement draws an empty composer.

### Questions that take keyboard input

The delivery thread calls `AgentProfile::question_dialog` on the visible rows drawn
since launch. A match at the commit point stops the paste, including a paste-only send.
For a submit, it also checks while waiting for the pasted text to appear and before
each Enter. A match there stops the next Enter. The paste and an earlier Enter attempt
may already have reached the agent. After an Enter, delivery evaluates the usual
composer evidence to determine whether the submission succeeded.

After a post-paste match, delivery rechecks which program owns the terminal. If the
shell has taken it back during the same launch, delivery sends Ctrl-C to clear the
inherited draft and reports `ShellOnly`. Delivery checks the launch before queueing
that interrupt and again before marking the agent gone. A different or unknown owner
gives `ForegroundUnproven`. For an agent
question, the ticket and delivery event report `Aborted(DialogBlocking)` and the
question stays available for the user to answer. The startup gate and `blocking()`
stay as they were in this case. Inspect the session before sending again. Recognition
depends on the dialog layouts measured for the profile, and the screen can change
between a check and its write.
If a redraw invalidates the observation, delivery checks again. An unavailable check
at the end of the verification window gives `SubmitUnverified`.

| Built-in profile | Measured screen that takes keyboard input |
| --- | --- |
| Claude Code 2.1.296 | `AskUserQuestion` single and multiple questions, multi-select, and the final answer review. [Recorded menu](../tests/fixtures/claude-2.1.296-question-single.txt) · [Recorded review](../tests/fixtures/claude-2.1.296-question-multipage-review.txt) |
| Codex CLI 0.154.0 | Plan mode `request_user_input`, including multiple pages and the notes editor. Its ordinary ready header can remain visible above the active question. [Recorded Plan question](../tests/fixtures/codex-0.154.0-question-plan.txt) · [Recorded notes](../tests/fixtures/codex-0.154.0-question-notes-empty.txt) |
| OpenCode 1.18.21 | The `question` picker with numbered choices, a custom-answer row and selection controls. [Recorded picker](../tests/fixtures/opencode-1.18.21-question.txt) |
| Cursor 2026.11.13-eacade1 | Shell approval offering “Run (once)” and “Skip & tell the agent what to do instead”. [Recorded renderer](../tests/fixtures/cursor-2026.11.13-shell-approval-renderer.txt) |

The Claude, Codex and OpenCode recordings used isolated CLI homes and local model peers
on macOS arm64. Two Claude replies quote the menu text above a fresh composer.
[Short reply](../tests/fixtures/claude-2.1.296-prose-dialog-footer.txt) · [Scrolled reply](../tests/fixtures/claude-2.1.296-long-reply-select-hint.txt)

The Cursor recording used the official Darwin arm64 distribution's `decision-surface`
component, shell-decision option builder and Ink terminal renderer with `pwd` as
sample input. It measures recognition of that menu. Authenticated startup, composer
behavior and command execution require separate evidence. [Capture metadata](../tests/fixtures/cursor-2026.11.13-shell-approval-renderer.meta)

### `Ticket` and `DeliveryOutcome`

`send()`, `reset()`, and `reset_and_send()` return a `Ticket` immediately:
- `ticket.id() -> TicketId` (1-based monotonic per `AgentTerminal`).
- `ticket.wait(timeout) -> Option<DeliveryOutcome>` (blocks up to `timeout`).
- `ticket.try_outcome() -> Option<DeliveryOutcome>` (non-blocking poll).
- *(With feature `tokio`)*: `ticket.outcome().await -> DeliveryOutcome`.

Possible `DeliveryOutcome` values:

| Outcome | Meaning |
| --- | --- |
| `Delivered` | Pasted, and (with `submit: true`) a composer transition was verified on screen. Terminal evidence, not a provider protocol ACK. Never the result of the unverified Enter (`UnverifiedEnter`). |
| `PastedUnsubmitted` | Shell remained in front after one relaunch; single-line text placed inertly on the shell input line without Enter. |
| `Aborted(reason)` | Delivery stopped. The reason describes which input may already have reached the terminal. |

### `AbortReason` Reference

| Variant (`as_str()`) | Cause |
| --- | --- |
| `NotConnected` (`"not_connected"`) | Session ended or internal monitor failed/overflowed. Immediate refusal if already disconnected. |
| `ShellOnly` (`"shell_only"`) | Shell stayed in front under `ShellFallback::Fail` / `strict`, multi-line/unclearable text, or shell returned to foreground after paste (controller sends Ctrl-C to clear shell line). |
| `ForegroundUnproven` (`"foreground_unproven"`) | Another program owns the terminal, or foreground confidence is rejected by `ForegroundPolicy` (e.g. Windows heuristic under `ExactOnly`). |
| `TrustPromptBlocking` (`"trust_prompt_blocking"`) | A startup/trust dialog was on screen where the message or verification would go. |
| `DialogBlocking` (`"dialog_blocking"`) | The profile recognized an active question before the paste or a subsequent Enter. Inspect the session before sending again. |
| `ResetRejected` (`"reset_rejected"`) | After an explicit reset's Enter, the profile recognized a fresh refusal from the agent. A queued follow-up in the same job is withheld. |
| `AgentWorking` (`"agent_working"`) | Opt-in turn gate only (`Timing::reset_turn_wait`): the agent's activity still read `Working` when the reset's wait ran out. Nothing was typed (no reset, no Enter, no follow-up). Heuristic evidence, not proof that a turn is running. |
| `Revalidate` (`"revalidate"`) | `Revalidate::Sync` returned `false`/panicked, or `Revalidate::Handshake` received `false`/timed out. |
| `SubmitUnverified` (`"submit_unverified"`) | Delivery could not verify the pasted text or its submission, obtain a current dialog check, or distinguish fresh reset evidence. Enter may already have reached the agent. Under `UnreadableComposer::EnterOnce` this is also the result, with no Enter, when no quiet output followed the paste. It is also the result when a `reset_and_send` withholds its follow-up after an unverified reset. **Do not auto-resend.** |
| `UnverifiedEnter` (`"unverified_enter"`) | Only with `UnreadableComposer::EnterOnce`: the profile could not read its composer, so exactly one Enter was written **without composer evidence** after a quiet echo of the paste and the pre-Enter checks. It is not `Delivered` and is never retried. **Do not auto-resend.** |
| `Disposed` (`"disposed"`) | `AgentTerminal` was dropped before completion. |
| `WriteFailed` (`"write_failed"`) | Underlying PTY write failed. |
| `Unsupported` (`"unsupported"`) | `reset()` / `reset_and_send()` called without a profile or on a profile with `reset_command() == None`. |
| `EmptyText` (`"empty_text"`) | Nothing remained after stripping control characters (`\t` and `\n` kept; `\r` becomes `\n`). |
| `InputTooLarge` (`"input_too_large"`) | Raw text exceeded `AgentLimits::max_message_bytes` (refused immediately, **no `Event::Delivery`**). |
| `QueueFull` (`"queue_full"`) | `AgentLimits` byte or job budget exhausted (refused immediately, **no `Event::Delivery`**). |

> **Never auto-resend `SubmitUnverified` or `UnverifiedEnter`:** The agent may have already accepted the message and begun executing before redrawing its composer (or the profile may simply lack composer-read support, as with `opencode` and `cursor`). By default `Timing::submit_retry_max` is `0` (Enter is sent at most once). Raising `submit_retry_max` enables extra Enter attempts when text still appears in the composer, which can double-submit if the CLI redraws late. The unverified Enter is never retried.

---

## Conversation Resets (`reset` & `reset_and_send`)

- `reset()` submits the profile's reset command (`/clear` for Claude and Codex, `/new` for Pi, OpenCode and Cursor). Its default `ShellFallback::PasteInert` can leave a single-line command on the shell input line without Enter and return `PastedUnsubmitted`.
- `reset_with(unreadable_composer)` is `reset()` with a choice for a composer the profile cannot read. `reset()` uses `UnreadableComposer::Refuse`.
- `reset_and_send(text, opts)` reserves one queue slot and `text.len() + cmd.len()` bytes for one ticket. Both steps use `ShellFallback::Fail` and check for blocking questions. The reset uses `strict: false` and `Revalidate::None`. Both steps use the caller's `unreadable_composer`. Only a delivered reset permits the follow-up by default. The follow-up uses `submit: true` and the caller's `strict` and `revalidate` settings.

With `UnreadableComposer::EnterOnce`, a reset command the profile cannot read gets one
unverified Enter under the same conditions as a send. Delivery still checks for a
fresh refusal (`ResetRejected`) as fresh output settles, and the ticket reports
`UnverifiedEnter`. `reset_and_send` pastes its follow-up after such a reset only when
fresh output after the reset's Enter settled within `startup_max`. Otherwise it
withholds the follow-up and reports `SubmitUnverified`. A compound job whose reset
was unverified never reports `Delivered`; its best result is `UnverifiedEnter`.
**Risk:** nothing proves that the reset started a new conversation. The follow-up can
reach the old conversation, or the composer of a CLI still processing the reset, where
it may be lost or submitted later. Neither half is retried or resent.

During submit verification, both reset methods compare the screen with the rows
visible just before Enter. If the profile recognizes a fresh refusal, the ticket and
delivery event report `Aborted(ResetRejected)`, even if the composer cleared.
After verifying submission, both methods also check the response as fresh output
settles (`startup_quiet`, capped at `startup_max`). The compound job checks again
before pasting the follow-up, including after a host handshake. The paste stays bound
to the launch that received the reset. A relaunch between the final check and the
paste withholds the message and gives `SubmitUnverified`.

The built-in Codex profile recognizes the busy-turn `/clear` diagnostic recorded
with Codex CLI 0.169.0. See the [120-column capture](../tests/fixtures/codex-0.169.0-clear-refused.txt)
and the [40-column capture](../tests/fixtures/codex-0.169.0-clear-refused-wrapped.txt).

If a redraw makes a refusal indistinguishable from one already on screen, or a
current observation remains unavailable, the ticket reports `SubmitUnverified`.
Either abort withholds the follow-up. Enter may already have reached the agent, so
inspect the session before retrying. A refusal can scroll away between observations.
`Delivered` confirms observed submission. Verifying that a new conversation exists
requires separate evidence.

Both reset methods use at most one Enter for the reset command and allow at least
`startup_max` for submit verification. An ordinary `send` that exactly matches the
configured reset command uses the same Enter limit and verification window. It still
reports ordinary message outcomes.

### Waiting for a running turn (opt-in)

A host may request a reset in response to something the agent did inside its own turn,
for example a tool call that says "this phase is done, start the next one fresh" while
the turn is still streaming. By default the reset command is typed as soon as the agent
is ready, so it lands in that turn. Codex refuses `/clear` during a task
(`ResetRejected`). What Claude, Pi, OpenCode and Cursor do with a reset typed mid-turn
(queue it, interrupt the turn or drop it) is not recorded; those resets report the
ordinary composer evidence.

Set `Timing::reset_turn_wait` to a nonzero bound to hold `reset()` and the reset step of
`reset_and_send()` while `activity()` is `Working`:

```rust
use std::time::Duration;
use agent_link::agent::{AgentSpec, ProfileRegistry, Timing};

let profile = ProfileRegistry::builtin().get("codex").unwrap();
let agent = AgentSpec {
    timing: Timing { reset_turn_wait: Duration::from_secs(120), ..Timing::default() },
    ..AgentSpec::new(profile)
};
```

- The wait starts when the ready job first finds the agent working. The reset rechecks activity under
  the terminal writer lock before queuing its paste. If it sees `Working`, it returns
  to the gate with the remaining time. Still `Working` at the end ⇒ `Aborted(AgentWorking)`
  with nothing typed (no reset, no Enter, no follow-up). Retrying later cannot duplicate
  input from that attempt.
- Every 250 ms the gate checks whether time remains before starting a foreground poll. The poll applies its result only while the same launch is still working. With the shell in front the agent left (an
  agent killed mid-turn leaves its spinner title, and `Working`, behind): it is marked
  gone, and the reset relaunches it as any delivery does (`reset_and_send` then follows
  `ShellFallback::Fail`). Another program in front ends the reset `ForegroundUnproven`,
  a recognized question `DialogBlocking`.
- Teardown (`Disposed`) and the session's end or a monitor failure (`NotConnected`) end
  the wait at once. `interrupt()` is never held by it; when Ctrl-C ends the turn (or the
  agent), the waiting reset proceeds. Tickets have no cancel operation; a host that wants
  a shorter wait uses a shorter bound.
- The waiting job keeps its queue position and admission reservation, and later
  deliveries queue behind it. The wait sleeps on the controller's condition variable
  without holding the state lock, and the wait itself publishes no event: the ticket
  stays pending.

Evidence level: `Working` is a Braille title spinner or a fresh OSC 9;4 progress report
(see `AgentProfile::signals`). Among the built-in profiles only Codex has a recorded
spinner (Codex 0.154.0). Claude's title glyphs are not Braille, Pi showed no spinner in
its measured turns, OpenCode and Cursor turns were not measured, and no built-in profile
has recorded OSC 9;4 progress. An agent without either signal never reads as `Working`,
so its resets are not held. The gate makes a reset typed into a running turn less
likely; it does not prove that the turn ended. An agent can work without either signal,
and the profile's `reset_rejected` check still runs after the reset's Enter. The offline
tests use the scripted fake agent's spinner; the gate has not been validated against a
live Codex turn.

---

## Admission Limits (`AgentLimits`) & Monitor Overflow

`AgentSpec::limits` (`AgentLimits`) defaults to:
- `max_message_bytes`: **256 KiB** (`262_144` bytes, measured on raw text before sanitization).
- `max_pending_bytes`: **4 MiB** (`4_194_304` bytes across queued, running, and unpublished-completion jobs).
- `max_pending_jobs`: **128** jobs (including unpublished completions).

Capacity is released only after `Event::Delivery` finishes publishing, so draining your event receiver keeps admission flowing. Rejected calls (`InputTooLarge`, `QueueFull`, `NotConnected`) resolve their `Ticket` immediately without launching an agent or emitting `Event::Delivery`.

Separately, the internal controller monitor queue retains at most **1,024 events** (max **8 KiB** payload each). If the monitor overflows, automation permanently disables for that session (`NotConnected`), `blocking` lifts, and raw PTY events continue normally.

---

## Timing Configuration (`Timing`)

All `Duration` fields in `AgentSpec::timing` are clamped to `24 hours` at spawn. Key defaults:

| Field | Default | Role |
| --- | --- | --- |
| `startup_quiet` / `startup_max` | `450 ms` / `3 s` | Fallback settle after launch/dialog keys |
| `trust_watch` / `ready_dialog_watch` | `12 s` / `1 s` | Startup dialog watch window; post-ready late-dialog window |
| `dialog_settle` / `approve_cooldown` | `300 ms` / `350 ms` | Delay before first dialog key; min spacing between keys |
| `approve_attempts` / `nav_presses` | `2` / `4` | Max Enters / arrow keys per dialog |
| `startup_buffer_chars` | `16,000` | Rolling raw output window scanned for dialogs |
| `pre_paste_quiet` / `pre_paste_max` | `120 ms` / `2 s` | Wait for quiet output before pasting |
| `paste_echo_quiet` / `paste_echo_max` | `250 ms` / `2 s` | Wait after paste before pressing Enter |
| `submit_verify_quiet` / `submit_verify_window` | `250 ms` / `700 ms` | Submit verification quiet & per-Enter window |
| `submit_retry_max` | `0` | Extra Enter retries (opt-in; disabled by default) |
| `idle_debounce` / `progress_stale` | `600 ms` / `2.5 s` | `Activity::Idle` debounce; OSC 9;4 stale expiry |
| `reset_turn_wait` | `0` (off) | Opt-in bound on a reset's wait while `Activity::Working` ([turn gate](#waiting-for-a-running-turn-opt-in)) |
| `probe_timeout` / `revalidate_timeout` | `8 s` / `10 s` | Probe command deadline; suggested handshake timeout |

---

## Built-in Profiles & Registry

`ProfileRegistry::builtin()` registers six built-in profiles in order: `claude`, `opencode`, `pi`, `codex`, `cursor`, `antigravity`.

| ID | Launchers | PTY Unattended Flags / Env | Pre-trust (`FlagsOnly`) | Reset | Composer Verification |
| --- | --- | --- | --- | --- | --- |
| `claude` | `claude` | `--permission-mode bypassPermissions` (if `accepts_bypass_warning()`) | None (steers Trust + BypassWarning, or [only BypassWarning](#leaving-a-startup-dialog-to-the-user); Bypass persists in `~/.claude/settings.json`) | `/clear` | Measured (`ClaudeProfile::accepting_bypass_warning(false)` omits flag) |
| `codex` | `codex` | `--dangerously-bypass-approvals-and-sandbox` (plus `-c check_for_update_on_startup=false` always; see [updates](permissions-and-probes.md#automatic-updates)) | `-c projects={"<cwd>"={trust_level="trusted"}}` (non-persistent; skipped under `cmd.exe`) | `/clear` | Measured (also steers FullAccess & UpdatePrompt; vetoes `model: loading`) |
| `pi` | `pi` | *(none needed)* | `--approve` (non-persistent; dialog steering uses `PiTrust::Persist` by default or `PiTrust::SessionOnly`) | `/new` | Measured (reads between `────` rules) |
| `opencode` | `opencode` | `OPENCODE_PERMISSION={"*":"allow"}` env default | None (no startup dialog) | `/new` | **Unreadable** (`SubmitUnverified` on submit; opt-in `UnreadableComposer::EnterOnce`: one unverified Enter, `UnverifiedEnter`) |
| `cursor` (**WIP**) | `cursor-agent`, `agent` | `--force` (on `agent`) | `--trust` (**persists** `~/.cursor/projects/<slug>/.workspace-trusted`) | `/new` | **Unreadable** (`SubmitUnverified` on submit; opt-in `UnreadableComposer::EnterOnce`: one unverified Enter, `UnverifiedEnter`) |

`antigravity` (`agy`) provides a raw command plan through `AgentProfile::launch`.
Use the plan's program and arguments with `SpawnSpec::direct`, merge its environment
with `LaunchPlan::merge_env_into`, and use `Terminal::spawn` for a user-operated
PTY. `AgentTerminal` returns `Error::Unsupported` before starting a shell or child
for this profile. The user handles startup choices, including Terms of Service &
Data Use. For programmatic prompting and session restoration use the ACP adapter.
The plan's environment also
[turns off automatic updates](permissions-and-probes.md#automatic-updates).
[Antigravity ACP](rpc-and-native-adapters.md#google-antigravity-cli)
· [Recorded checks](antigravity-validation.md)

With the optional `turns` feature, `opencode` also offers a best-effort ambient reply feed from its TUI's own server. It requires `AgentTerminal::spawn_with_ambient_feed`, which launches OpenCode with a loopback port and a fresh password. [Ambient OpenCode feed](pty-ambient-turns.md#opencode)

Cursor's authenticated `--force` startup/composer behavior remains unverified. Its
profile is available for experimentation; the recorded trust and signed-out login
screens do not establish authenticated composer compatibility. See the
[WIP validation scope](permission-validation.md#cursor-work-in-progress).

For `opencode` and `cursor`, [`UnreadableComposer::EnterOnce`](#unreadable-composers-opt-in)
writes one Enter without composer evidence. Offline tests use a fake agent with an
unreadable composer. No live run against either CLI shows that its Enter submits a
pasted message.

Profiles also give each agent's name, home page, sign-in command, and config folder,
key, routing and login storage variables. They can check the arguments and variables that
an operator adds, too. `RpcLaunch::for_profile`, `claude::launch_with_options` and
`DirectLaunchBuilder` check extra arguments. Nothing checks variables or `AgentSpec`, so the
host must do that. [Profile facts](permissions-and-probes.md#profile-facts)

Replace a built-in or register your own profile using `ProfileRegistry::register(Arc::new(...))`:

```rust
use std::sync::Arc;
use agent_link::agent::profiles::{ClaudeProfile, PiProfile, PiTrust};
use agent_link::agent::ProfileRegistry;

let mut registry = ProfileRegistry::builtin();
registry.register(Arc::new(ClaudeProfile::accepting_bypass_warning(false)));
registry.register(Arc::new(PiProfile::with_trust(PiTrust::SessionOnly)));
```

### PTY model and reasoning effort

| Built-in profile | Model argv | Optional effort argv | Accepted effort levels |
| --- | --- | --- | --- |
| Claude | `--model <id>` | `--effort <level>` | `low`, `medium`, `high`, `xhigh`, `max` |
| Codex | `-m <id>` | `-c model_reasoning_effort=<level>` | `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `ultra`, `persistent` |
| Pi | `--model <id>` | `--thinking <level>` | `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` |
| OpenCode | `-m <id>` | None: a requested effort returns `Error::Unsupported` | — |
| Cursor, Antigravity | Explicit choices return `Error::Unsupported`. | — | — |

`AgentProfile::efforts()` returns these levels, and launches check choices against the same
lists. It's empty by default, so for a host profile, an empty list doesn't mean that every
effort is refused. RPC launches that can choose a model use the same levels, but can need
different arguments.
[RPC choices](rpc-and-native-adapters.md#choosing-the-program-model-and-extra-arguments)

Claude Code 2.1.327 and Pi 1.5.2 list these flags and levels in `--help`.
Pi treats `--model=…` and `--thinking=…` as extension flags. Either can appear
in custom launch arguments alongside an explicit model and effort.
[Claude Code 2.1.327 package](https://registry.npmjs.org/@anthropic-ai/claude-code-darwin-arm64/2.1.327) ·
[Pi 1.5.2 CLI parser](https://github.com/earendil-works/pi/blob/b4afdddf44e059c67ccf5097e5317d913521b470/packages/coding-agent/src/cli/args.ts)

Codex CLI 0.170.0 defines the model switch and config override syntax in its argument
parser. The profile maps the named reasoning efforts from that version to fixed
strings for the `model_reasoning_effort` config key.
[Model flag](https://github.com/openai/codex/blob/29eb79e9866b3262a777fdf8195c1b9e63684c91/codex-rs/utils/cli/src/shared_options.rs#L22-L24) ·
[Config overrides](https://github.com/openai/codex/blob/29eb79e9866b3262a777fdf8195c1b9e63684c91/codex-rs/utils/cli/src/config_override.rs) ·
[Config schema](https://github.com/openai/codex/blob/29eb79e9866b3262a777fdf8195c1b9e63684c91/codex-rs/core/config.schema.json#L8809) ·
[Effort labels](https://github.com/openai/codex/blob/29eb79e9866b3262a777fdf8195c1b9e63684c91/codex-rs/protocol/src/openai_models.rs#L91-L103)

OpenCode's `-m` is listed by opencode 1.18.21's TUI help per prior measurement;
not re-recorded here; opencode 2.x not covered. The profile's compatibility record
for the flag is therefore a `Declaration`, separate from the synthetic argv tests.
The same measurement found no effort option on the TUI command (`--variant` exists
on `opencode run` only, which the profile does not launch). A choice with an effort
is refused rather than launched without it; omit the effort to select only the model.
Base arguments that already spell `-m…`, `--model` or `--model=…` return
`Error::InvalidInput`. The unattended `OPENCODE_PERMISSION` environment default
applies as it does without a selection.

Synthetic launch tests check argv construction and quoting for POSIX shells, fish,
and `cmd.exe`. The CLI resolves the model and its available effort levels for the
account when launched. [Profile launch tests](../tests/profiles_launch.rs)

---

## Writing a Custom `AgentProfile`

Implement `agent::AgentProfile` (`Send + Sync`) to support another CLI or customize screen detection:

- **Required methods:**
  - `id(&self) -> &str`
  - `dialog(&self, text: &str) -> Option<Dialog>` — report startup prompts here. The startup gate can steer them using `key`. A `None` key leaves the prompt to the user. The method accepts screen text or raw rolling output, which you can normalize with `screen::normalize(text)`.
  - `input_ready(&self, screen: &str) -> bool` — recognize the ready composer; return `false` for dialogs or unreadable screens.
- **Important defaulted methods:**
  - `leaves_dialog_to_user(&self, kind: DialogKind) -> bool` — `true` means that the gate recognises this kind of startup dialog but never sends it a key. Always give the same answer for a kind. The default is `false`, so a profile that wraps another must pass this on. [Rules](#leaving-a-startup-dialog-to-the-user)
  - `leaving_trust_to_user(&self) -> Option<Arc<dyn AgentProfile>>` — a copy that leaves only `DialogKind::Trust` to the user. The default is `None`.
  - `question_dialog(&self, screen: &str) -> bool` — recognize a question currently taking keyboard input. The default returns `false`. Claude, Codex, OpenCode and Cursor override it for the measured layouts above. Use `detect::dialog_at_bottom` with markers from a recorded version of the CLI. It skips blank rows and recognized rules or box edges below the footer. A redrawn empty composer such as `❯` closes the block.
  - `launchers(&self) -> &'static [&'static str]`
  - `launch(&self, perms, trust, cwd, shell) -> LaunchPlan`
  - `model_args(&self, choice: &ModelChoice, base_args: &[String]) -> Result<Vec<String>>` — return unquoted words for the entire selection. Check the base arguments for duplicate settings of the requested fields in the CLI's option syntax. Return `InvalidInput` for a conflict and `Unsupported` for an unmapped choice or effort. The default returns `Unsupported`.
  - `pending_input(&self, screen, sent) -> Option<bool>` — defaults to `detect::pending_input_default(screen, sent)` (`Some(true)` = still in composer, `Some(false)` = submitted/cleared, `None` = unreadable).
  - `reset_command(&self) -> Option<&'static str>`
  - `reset_rejected(&self, fresh_screen: &str) -> bool` — defaults to `false`. Match a complete refusal in its recorded CLI layout. The controller also runs the matcher against the pre-Enter rows to distinguish an old notice exposed by a redraw.
  - `signals(&self) -> SignalHints`
  - `login_check(&self) -> Option<LoginCheck>`
  - `sign_in_markers(&self) -> &'static [(SignInMarker, SignInMethod)]` — exact `login_check` output that shows how the account is signed in. The default is none, so the type is unknown. Only list output from a real check. Your profile never sees the output itself.
  - `rpc_launch_with_options(&self, options: &RpcLaunchOptions) -> Result<RpcLaunch>`
  - `rpc_overrides(&self) -> RpcOverrides` — reports separately whether RPC launches apply a program, model and extra arguments. The default is none, so `RpcLaunch::for_profile` refuses them. Report one only if `rpc_launch_with_options` applies it: the profile's own arguments first, then the model, then the extra arguments, all before any `--`. Build the value with `RpcOverrides::default().with_model(true)` and similar. Terminal launches don't use it.
  - `options_end(&self, args: &[String]) -> usize` — the index of the `--` that ends the options in the launch's own arguments, or their number if there isn't one. The launch builders add options there, and so do built-in profiles that add their own flags after custom permission arguments. The default finds the first standalone `--`. Override it if an option can take `--` as its value.
  - `check_user_args(&self, args: &[String]) -> Result<()>` — refuses extra arguments that conflict with the launch. The default accepts everything.
  - `compatibility(&self) -> Compatibility`

Use helpers in `agent::detect` (`has_all`, `has_any`, `from_last`, `selected_option`, `steer_two`, `pending_input_where`, `composer_holds`) and keep callbacks fast — they run outside the controller lock, and stale results (when screen/state revisions changed while running) are discarded automatically.

Runnable example: [`examples/custom_profile.rs`](../examples/custom_profile.rs) (`cargo run -p agent-link --example custom_profile`).
