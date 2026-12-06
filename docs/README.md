# `agent-link` User Manual

`agent-link` (`agent_link` in Rust) integrates external AI agent CLIs into Rust host
applications through pseudo-terminal (PTY) sessions and structured stdio transports. It has
no UI or host-framework dependency: your application owns rendering and UX while the crate
manages child lifecycles, bounded event streams, startup steering, verified message delivery
and protocol framing.

> **Version:** `0.4.1` · **Edition:** Rust 2024 · **MSRV:** 1.85 · **License:** MIT

Only **macOS** has verified native runtime results. Linux and Windows runtime support
remains unverified; see [platform evidence](../README.md#platforms). The built-in Cursor
profile is **work in progress**, with authenticated startup/composer validation pending.

---

## Choosing an Integration Layer

Pick the smallest layer that fits how you talk to the agent:

| Need | API | Feature | Guide |
| --- | --- | --- | --- |
| Raw shell or CLI on a PTY | `pty::Terminal` | always on | [PTY & Screen](pty-and-screen.md) |
| Headless terminal model & signals | `screen::Vt100Model`, `ScreenSnapshot` | `screen` (default) | [PTY & Screen](pty-and-screen.md#headless-screen-model-screen-feature) |
| Interactive agent CLI with startup & verified paste | `agent::AgentTerminal`, `ProfileRegistry` | `agent` (default) | [Agents & Delivery](agents-and-delivery.md) |
| Relay an interactive question and answer its current ID | `agent::questions::AnswerTicket` | `questions` | [PTY questions](agents-and-delivery.md#pty-questions) |
| Best-effort questions from any PTY (Claude, Codex, OpenCode), corroborated on screen or owner-checked | `AgentTerminal::observe_ambient_transcript_questions`, `agent::questions::opencode::OpenCodeAmbientQuestions` | `questions` | [Ambient questions](agents-and-delivery.md#best-effort-ambient-questions) |
| Isolated Codex, Pi and Cursor PTY turn observations | `agent::turns::TranscriptReceiver` | `turns` | [Isolated PTY sources](pty-transcript-sources.md) |
| Final replies from an exclusive-writer Claude PTY | `agent::turns::TurnReceiver` | `turns` | [Claude PTY final replies](agents-and-delivery.md#claude-pty-final-replies) |
| Best-effort replies from any PTY, no attribution guarantee | `agent::turns::ambient::AmbientReceiver` | `turns` | [Ambient PTY turns](pty-ambient-turns.md) |
| Best-effort OpenCode replies from its TUI's own server | `AgentTerminal::spawn_with_ambient_feed`, `agent::turns::ambient::AmbientFeed` | `turns` | [Ambient OpenCode feed](pty-ambient-turns.md#opencode) |
| Attach application CLI/MCP tools to an agent run | `tools::AgentTools` | `tools` | [Application Tools](application-tools.md) |
| Find an agent's program and the final `PATH` for its process | `program::find_program` | `agent` | [Finding a program](permissions-and-probes.md#finding-a-program-program) |
| Keep a launch's environment after shell startup files run | `final_env::FinalEnv`, `rpc::RpcSpawn` | `agent`, `rpc` | [The final environment](permissions-and-probes.md#keeping-the-final-environment-final_env) |
| Check whether CLIs are installed & signed in | `probe::probe_agents`, `probe_agents_detailed` | `probe` | [Permissions & Probes](permissions-and-probes.md) |
| Check one instance, and how its account is signed in | `probe::probe_profile_detailed` | `probe` | [Checking one instance](permissions-and-probes.md#checking-one-instance-probe_profile_detailed) |
| Look up the models that an agent offers, without sending a prompt | `probe::probe_models` | `probe-models` | [Looking up models](permissions-and-probes.md#looking-up-models-probe_models) |
| Headless Codex, Claude, Pi and ACP agents through one code path: readiness, turns, approvals, Pi's dialogs, resume | `session::Session`, `SessionSpec` | `session` | [Unified Sessions](sessions.md) |
| Raw JSON-lines over stdio | `rpc::RpcChild` | `rpc` | [RPC & Native Adapters](rpc-and-native-adapters.md#generic-json-lines-rpc-rpc) |
| The Codex app-server adapter beneath `session` | `codex::CodexAppServer` | `codex` | [RPC & Native Adapters](rpc-and-native-adapters.md#codex-app-server-codex) |
| The ACP stable-v1 adapter beneath `session` | `acp::AcpClient` | `acp` | [RPC & Native Adapters](rpc-and-native-adapters.md#agent-client-protocol-acp) |
| The Claude stream-json adapter beneath `session` | `claude::ClaudeSession` | `claude` | [RPC & Native Adapters](rpc-and-native-adapters.md#claude-stream-json-claude) |
| The Pi RPC adapter beneath `session`: prompts, aborts, exact session identity and extension dialogs | `pi::PiSession` | `pi` | [RPC & Native Adapters](rpc-and-native-adapters.md#pi-rpc-pi) |
| Versioned cross-adapter event projection | `portable::EventV1` | `codex`, `acp`, `claude`, `pi`, or `transcript` | [RPC & Native Adapters](rpc-and-native-adapters.md#portable-event-projection-portable) |
| Opt-in bounded native approval callback pool | `approvals::Executor` | `approvals` | [RPC & Native Adapters](rpc-and-native-adapters.md#native-approval-callbacks-approvals) |
| Async streams, awaitable tickets & async teardown | `async_api::EventStream`, `kill_async` | `tokio` | [Async & Presentation](async-and-presentation.md#async-integration-tokio-feature) |
| Multi-viewer raw PTY fanout with slow-viewer drops | `observers::ObserverHub` | `observers` | [Async & Presentation](async-and-presentation.md#pty-observer-fanout-observers-feature) |
| Bounded transcript presentation projection | `transcript::Projector` | `transcript` | [Async & Presentation](async-and-presentation.md#transcript-projection-transcript-feature) |
| Agent descriptions and form fields for a settings UI, host roles, and saved settings | `agent-link-config` | separate package | [Workspace Crates](workspace-crates.md#agent-link-config-config) |
| Durable SQLite worker supervision, Unix daemon, HTTP/SSE | Workspace sibling crates | separate packages | [Workspace Crates](workspace-crates.md) |

---

## Feature Flags

Add the crate from crates.io. Choose one dependency entry:

```toml
[dependencies]
# Default: PTY + headless screen (`vt100`, `regex`) + interactive agent profiles
agent-link = "0.4"

# Minimal core: PTY sessions, env, shell, identity, resolve, proc only
# agent-link = { version = "0.4", default-features = false }

# Common combinations
# agent-link = { version = "0.4", features = ["session"] }
# agent-link = { version = "0.4", features = ["session", "tokio"] }
# agent-link = { version = "0.4", features = ["rpc", "probe", "tokio"] }
# agent-link = { version = "0.4", features = ["codex", "acp", "claude", "approvals"] }
# agent-link = { version = "0.4", features = ["tools", "codex"] }
```

For development, use `{ path = "../agent-link" }` instead of the version.

| Feature | Default | Implies | Extra dependencies | Purpose |
| --- | --- | --- | --- | --- |
| *(none)* | — | — | `portable-pty`, `crossbeam-channel`, `log`, `thiserror`, `libc` (Unix) / `windows-sys`, `anyhow` (Windows) | Core PTY, environment, shell, identity, path resolution, process helpers |
| `screen` | **yes** | — | `vt100`, `regex` | Headless terminal parser, normalized text, OSC/DEC signal tap |
| `agent` | **yes** | `screen` | — | `AgentTerminal`, built-in CLI profiles, startup gate, verified delivery |
| `questions` | no | `turns` | `serde_json/raw_value`, `httparse`, `base64`, `percent-encoding` | PTY questions, explicit answer tickets and session-bound OpenCode answers; best-effort ambient question sources |
| `turns` | no | `agent` | `serde`, `serde_json`, `httparse`, `base64`, `getrandom`, plus `rustix` and `sha2` on Unix and `close_fds` on macOS arm64 | Controlled Claude, Codex, Pi and Cursor transcript observation on macOS arm64; best-effort ambient observation on every platform, including OpenCode's loopback server feed |
| `tools` | no | `agent` | `serde_json`, `tempfile`, `url` | Per-run CLI/MCP attachment facade |
| `rpc` | no | `agent` | — | `RpcChild` JSON-lines stdio transport, tracked writes, strict UTF-8 |
| `probe` | no | `agent` | — | CLI installation and three-way sign-in probes, and fixed sign-in types |
| `probe-models` | no | `probe`, `claude`, `codex` | `tempfile` | Model lookups that never send a prompt |
| `serde` | no | — | `serde` | `Serialize` and `Deserialize` for [check and model lookup results](permissions-and-probes.md#saving-and-sending-results-serde) |
| `codex` | no | `rpc` | `serde_json` | Bounded Codex `app-server` v2 adapter |
| `acp` | no | `rpc` | `serde_json` | Bounded ACP stable-v1 adapter |
| `claude` | no | `rpc` | `serde_json` | Bounded persistent Claude `stream-json` adapter |
| `pi` | no | `rpc` | `serde_json` | Bounded adapter for Pi's RPC mode |
| `session` | no | `codex`, `acp`, `claude`, `pi` | `getrandom` | One session API over the four native adapters |
| `approvals` | no | — | — | Bounded worker pool for native approval callbacks (pair with `codex`/`acp`/`claude`) |
| `observers` | no | — | — | `ObserverHub` raw PTY fanout and `Terminal::attach_live_recovery*` |
| `transcript` | no | — | — | `Projector` bounded presentation view (also enables `portable` without `serde_json`) |
| `tokio` | no | — | `tokio` (`sync` + `rt` only) | `EventStream`, `Ticket::outcome`, `send_async`, `kill_async`, turn receiver `recv`; with `session`, `wait_async` on its tickets and `SessionEvents::recv`/`poll_recv` |
| `test-support` | no | — | — | **Development only.** Builds `agent-link-fake-agent` for test suites. Do not enable in applications |

---

## Core Design Contracts

These contracts guide host integration:

1. **Bounded memory and backpressure.** PTY event channels hold 1,024 events (16 for receivers attached after `Exit`); RPC receivers default to 8. Leaving a receiver alive without draining it stalls output reading for that session. Drop unused receivers immediately.
2. **Queued input, synchronous teardown.** `write`, `send`, and `send_line` enqueue bounded work without waiting for child writes. Dropping or calling `kill()` tears down the child process group (Unix) or Job Object / process tree (Windows), with a ~2 s direct-child reap wait. This is not a deadline for every host call: file logging performs synchronous I/O under the recovery lock and can delay attachment, resize, and teardown. Drop handles outside your own locks, and use `kill_async()` in async code.
3. **Tickets are authoritative; events are best effort at shutdown.** Always retain and inspect `Ticket` / `RequestTicket` / `RpcWriteReceipt` outcomes. On shutdown, outstanding tickets settle immediately while final events are omitted if a receiver is full.
4. **YOLO / unattended permissions by default.** Built-in PTY and RPC profile launches pass unattended flags (and disable Codex's sandbox) unless you configure `Permissions::AgentDefault` or `Permissions::Custom`. Folder trust (`TrustPolicy`) defaults to *off* (user answers dialogs).
5. **Diagnostic privacy.** RPC payloads, command arguments, and stderr require `RpcSpawnSpec::trace = true` before transport logging. `EnvPolicy` and probe report debugging redact environment values and version output. Raw PTY output, replay logs, and native event payloads still contain child-produced content. Agent controller diagnostics have a separate [trace policy](permissions-and-probes.md#diagnostic-tracing--privacy).

---

## Wiki Chapters

1. [Getting Started](getting-started.md) — installation, quickstart recipes for PTY shells, interactive agents, and stdio RPC.
2. [PTY & Screen](pty-and-screen.md) — `Terminal`, `SpawnSpec`, `ScreenConfig`, `Vt100Model`, `EnvPolicy`, `TerminalIdentity`, foreground detection, and process helpers.
3. [Agents & Delivery](agents-and-delivery.md) — `AgentTerminal`, built-in profiles, startup dialogs, `SendOptions`, `Ticket`, `Revalidate`, `Timing`, and custom `AgentProfile`s.
4. [Permissions & Probes](permissions-and-probes.md) — `Permissions`, `TrustPolicy`, `AgentProfile::compatibility()`, `program::find_program`, `final_env::FinalEnv`, `probe_agents_detailed`, `probe_profile_detailed`, `probe_models`, the `serde` feature, and diagnostic tracing.
5. [Unified Sessions](sessions.md) — `session::Session` over Codex, ACP, Claude and Pi: `SessionSpec`, readiness, turn ends, reply text, scope and replay, approval tokens and policies, Pi's dialogs, async use, resume, and `Session::native`.
6. [RPC & Native Adapters](rpc-and-native-adapters.md) — `RpcChild`, `portable::EventV1`, `CodexAppServer`, `AcpClient`, `ClaudeSession`, `PiSession`, and `approvals::Executor`.
7. [Async & Presentation](async-and-presentation.md) — `tokio` adapters, `attach_recovery`, `observers::ObserverHub`, and `transcript::Projector`.
8. [Workspace Crates](workspace-crates.md) — `agent-link-config`, `agent-link-supervisor`, `agent-link-daemon`, and `agent-link-http`.
9. [Recipes & Troubleshooting](recipes-and-troubleshooting.md) — safe child replacement, fixture capture (`examples/capture.rs`), testing rules, and common failure modes.
10. [Adding an Agent](adding-an-agent.md) — the profile, its evidence, model lookup, driver and form fields, and tests for a new agent CLI.

## Compatibility Evidence

[Permission-default validation](permission-validation.md) records the versioned launch checks referenced by profile metadata. [Antigravity CLI validation](antigravity-validation.md) records a local-peer check of `agy` 1.5.17. [Agent launch evidence](agent-launch-validation.md) records opt-in checks of five installed CLIs: model lookup, sign-in status, resume, full access and model controls. Native-adapter evidence and limitations are described in [RPC & Native Adapters](rpc-and-native-adapters.md#validation-evidence). The session facade has been tested only against an offline fake agent on macOS, with no live CLI run; see [its evidence](sessions.md#validation-evidence). These records describe measured operations, not blanket support for future CLI versions.
