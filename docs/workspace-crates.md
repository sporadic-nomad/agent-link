# Workspace Companion Crates (`config`, `supervisor`, `daemon`, `http`)

Alongside the core `agent-link` crate, the repository workspace includes four companion crates:
- `agent-link-config` (`config/`), which can be published **only after an `agent-link` release has the APIs it uses**
- `agent-link-supervisor` (`supervisor/`), `agent-link-daemon` (`daemon/`) and `agent-link-http` (`http/`), which are **unpublished** (`publish = false`)

They are excluded from the published `agent-link` package on crates.io and do not add dependencies (such as SQLite or HTTP parsers), async runtimes, or modified `Drop` behavior to `agent-link`. Default Cargo commands at the repository root select `agent-link` only; pass `-p <crate>` to build or test them.

**Prev:** [Async & Presentation](async-and-presentation.md) · **Next:** [Recipes & Troubleshooting](recipes-and-troubleshooting.md)

---

## `agent-link-config` (`config/`)

Agent settings for a host application. For now, it describes agents and checks the host's configuration. It doesn't load, save or launch anything, and starts no processes.

```toml
[dependencies]
agent-link-config = { path = "../agent-link/config" }
```

### Drivers

`DriverRegistry::builtin()` describes the six built-in agents, and `register` adds the host's own. A driver ID can have up to 47 characters, which leaves room for the suffix of an extra account's ID, and can be registered only once. **Facts come from the [profile](permissions-and-probes.md#profile-facts).** The registry builds launches with full access, using `RpcLaunch::for_profile` and `DirectLaunchBuilder`. It offers only the transports, models and efforts that they accept. Nothing is started. **No extra arguments are tried:** terminals always offer them, and app sessions need `RpcOverrides::extra_args`.

| Agent | App sessions | Terminals |
| --- | --- | --- |
| Claude, Codex, Pi | model, effort, extra arguments | model, effort, extra arguments |
| OpenCode, Antigravity | extra arguments | extra arguments |
| Cursor (untested) | not available | extra arguments |

- **App sessions need `RpcOverrides::launcher`**, because hosts always choose the program. The other controls need their own override.
- **OpenCode's terminals don't offer a model.** The profile's `-m` comes from 1.18.21's help. In 2.4.2's help, only the `mini` and `run` subcommands have it, and terminals use neither. The profile's own terminal launches still add `-m` if a model is chosen, and what 2.4.2 does with it hasn't been tested.
- **Codex app sessions use the launch's model and effort only in new threads.** A resumed thread keeps its saved ones (0.172.0). The host must also send them in its thread parameters, which hasn't been tested live.
- **Offering a model or effort doesn't mean that the CLI was seen to use it.** Claude's, Codex's and Pi's options come from the help or source of versions 2.1.327, 0.170.0 and 1.5.2, and the tests check only the arguments. **The one exception is the model and effort in new Codex app session threads**, which were [tested live](agent-launch-validation.md) with 0.172.0. Nothing in terminals, or in Claude's or Pi's app sessions, has been tested live.
- **Efforts** come from `AgentProfile::efforts`, or from `Driver::with_efforts` if the host sets its own. Each transport leaves out any that its launches refuse. The model itself may support fewer.
- **`untested`** is set if the host says so, or if the profile's `compatibility()` has no evidence. Evidence covers only what it records, so `false` doesn't mean that everything was tested.
- **If a profile refuses the model name `model`**, for example because it needs `provider/model`, set another one to try with `Driver::with_sample_model`.
- **A profile can't say that it has no terminal,** because the default `launch()` always works. Use `Driver::without_terminal` for an agent that only runs over stdio.
- **MCP is off everywhere for now.**
- **`accounts`** means that the profile has a config folder variable and a passing [separation test](permissions-and-probes.md#profile-facts) on this operating system and architecture. No built-in has one yet. The installed version must be allowed too, which this crate doesn't check yet.

### Form Fields

A `FieldDescriptor` is text (any text, or a whole number in a range), a password, a select or a switch. It says where its value goes, so a UI can show it and a host can apply it without knowing the agent. Two built-ins have a field:

| Agent | Field | Where it goes |
| --- | --- | --- |
| Claude | Auto-compact window, from 100,000 to 1,000,000 tokens. **Its effect hasn't been proven** | `--autocompact`. It also reserves `CLAUDE_CODE_AUTO_COMPACT_WINDOW` |
| Cursor | API key (secret) | `CURSOR_API_KEY` |

- **A blank field adds nothing to a launch.** A default only shows what the agent does itself. A switch that's off adds nothing either, so its default is always `false`. Registration sets it if it's missing.
- **Visibility rules only affect the form.** A saved value is always used, so its field must stay visible. A rule depends on a select or a switch, where blank means its default, so a blank switch counts as off. Rules can't form a loop.
- **Secrets** can't have a default or go in an argument. Passwords are always secrets, and so must be any field that sets or reserves one of the profile's `api_key_env` variables. Selects and switches can't be.
- **Routing** fields choose where requests go, or as whom. Any field that sets or reserves one of the profile's `routing_env` variables becomes one, even if its value goes in an argument.
- **Targets must be unique in a driver**, including reserved variables. Case doesn't matter in variable names. A field can't set `PATH`, the home or Windows app data folders, a variable that the launch always sets (it would replace the field's value), the config folder, a login storage variable, a name that shells can't keep, or anything that `check_user_args` or `check_user_env` refuses. **Registration tries an example value for text in an argument, so check the real one before each launch.**
- **At least one available transport must be able to apply each field.** An argument needs one with extra arguments.

### Host Configuration

`Host::new` takes a `HostConfig` and the registry. **The host chooses its roles, accounts folder and secret store. The crate has no defaults for them.** A role's default is a built-in instance, or it follows another role.

It refuses duplicate roles, blank labels, missing roles and instances, loops, defaults that can't run app sessions, relative folders, folders with NUL in their path, and blank service names or ones with control characters. The accounts folder's path must also be UTF-8, because account paths are saved as exact text. It reads no files. Errors contain only valid IDs, and `Debug` output hides paths and the service name.

Test command:
```sh
cargo test --locked -p agent-link-config --all-features -- --test-threads=1
```

---

## `agent-link-supervisor` (`supervisor/`)

Application-hosted durable coordination for workers that must track intent and receipts across client disconnects or process restarts. Uses bundled SQLite (**requires a C compiler**), SHA-256 prompt digests, and `fs2` filesystem locks.

```toml
[dependencies]
agent-link-supervisor = { path = "../agent-link/supervisor", features = ["codex"] }
```

### Core Model & Lifecycle

1. **Provision & open:** provision an owner-only directory on a local filesystem and call `Supervisor::open(path, Binding { provider, session }, Limits::default())`. Acquires an exclusive `owner.lock` and opens the SQLite store.
2. **Runtime fence & recovery:** inspect `supervisor.fenced_runtime() -> Option<RuntimeId>`.
   - `resume(now, factory)` refuses with `Error::RecoveryRequired` if a prior birth fence is still active.
   - `adopt(id, now, factory)` attaches to a surviving runtime matching the fenced `RuntimeId`.
   - `confirm_stopped(id)` clears the fence only after your host positively proves the old runtime and any descendants have stopped (never inferred from silence or PID liveness alone).
3. **Leases & stop control:** keep a cloned `StopHandle` (`supervisor.stop_handle()`) on an independent control path, call `attach` / `renew` / `detach` for client leases, and call `tick(now)` periodically. Once all leases expire and `detached_ttl` elapses, `tick` triggers `stop.request()`.
4. **Durable submit & interrupt:**
   - `submit(id, payload)` persists `Outcome::SubmittedUnknown` before calling `Runtime::submit`. Replaying the same `(id, payload)` returns the stored receipt without calling the provider; reusing `id` with different bytes returns `Error::Conflict`. Unresolved prior turns block new submits with `Error::Busy`.
   - `interrupt(id, target)` targets a previously `Accepted` submit in the current incarnation.
   - `reconcile(binding, evidence)` advances `SubmittedUnknown -> Accepted -> Terminal` with exact native evidence before exposing terminal bytes.
5. **Drop & fences:** dropping `Supervisor` triggers `StopHandle::request()`, **leaving the durable runtime fence intact** so incomplete cleanup remains explicit after crashes or restarts.

### Defaults (`Limits`) & Optional `codex` Feature

- `Limits::default()`: `operations: 1,024`, `controls: 64`, `payload_bytes: 1 MiB`, `result_bytes: 16 KiB`, `database_bytes: 32 MiB`, `leases: 8`, `lease_ttl: 30 s`, `detached_ttl: 300 s`. (Persistence budgets are immutable once created.)
- Feature `codex` provides `codex::CodexRuntime` (`CodexRuntime::spawn`, `resume`, `poll_evidence`, `cleanup_complete`, `wait_cleanup_until`, `confirm_stopped`), bridging `CodexAppServer` with `request_timeout: 30 s` and `evidence_capacity: 64`.

Test command:
```sh
cargo test --locked -p agent-link-supervisor --all-features -- --test-threads=1
```

---

## `agent-link-daemon` (`daemon/`)

A local **Unix-only** foreground service and Rust client (`agent-link-daemon`) built on `agent-link-supervisor` for hosting one existing Codex thread per private `0700` directory. (Compiles on Windows, but refuses hosting/discovery there.)

### Running the Daemon & CLI Client

```sh
# 1. Create an owner-only directory on a local filesystem
mkdir -m 700 /private/path/my-worker

# 2. Start the foreground daemon for an existing Codex thread ID
cargo run --locked -p agent-link-daemon -- serve /private/path/my-worker EXISTING_FULL_THREAD_ID

# 3. Send JSON requests from another terminal
printf '%s\n' \
  '{"op":"status"}' \
  '{"op":"submit","id":"req-001","payload":"Reply briefly"}' \
  | cargo run --locked -p agent-link-daemon -- client /private/path/my-worker
```

### Protocol, Security & Bounds

- **Endpoint discovery & auth:** `serve` verifies directory ownership (`uid == geteuid()`, not symlink, mode `0700` or stricter), binds two `127.0.0.1:0` TCP listeners (ordinary ops + reserved `control` listener for `stop`), and writes `endpoint.json` (`0600`) containing `address`, `control`, and a random 256-bit hex `token`. `Client::connect(root)` injects `"token"` automatically.
- **Framing & operations:** 4-byte big-endian `u32` length-prefixed JSON (`FRAME_BYTES = 2 MiB`). Ops: `status`, `receipt`, `attach`, `renew`, `detach`, `submit`, `interrupt`, `stop`.
- **Timeouts:** leases default to `30 s`; idle client connections close after `2 s` (keepalive/renew must be `< 2 s`); detached expiry is `5 minutes` (even if native work is active).
- **Fences & explicit recovery:** restart after *any* previously born runtime fails closed until an operator establishes external containment/teardown evidence and calls `agent_link_daemon::recover(root, binding, limits, expected_runtime_id, proof_callback)`.

Test command:
```sh
cargo test --locked -p agent-link-daemon --all-features -- --test-threads=1
```

---

## `agent-link-http` (`http/`)

A bounded, authenticated, **read-only** loopback HTTP/1.1 + SSE presentation server (`agent-link-http`) wrapping an existing `Arc<Terminal>` via `observers::ObserverHub`. Provides no spawn, input, resize, approval, or mutation endpoints.

### Binding & Running the Example

```sh
# Generate a random 32..=256 printable ASCII bearer secret
export AGENT_LINK_HTTP_TOKEN="$(openssl rand -hex 24)"
cargo run -p agent-link-http --example observe
```

In Rust:
```rust,ignore
use std::sync::Arc;
use agent_link_http::{Config, Server};

let mut config = Config::new(secret_token); // defaults to 127.0.0.1:0
let server = Server::bind(Arc::clone(&terminal), config)?;
println!("Listening on http://{}", server.local_addr());
```

### Routes & Limits

All requests require `Authorization: Bearer <token>` (constant-time verified) and receive `Cache-Control: no-store`, `Connection: close`, `X-Content-Type-Options: nosniff`:
- **`GET /snapshot`:** returns JSON with an incarnation-scoped `cursor` (`"<incarnation>:<session>:<offset>"`), `session`, `offset`, `next_output_seq`, `geometry` (`rows`, `cols`), `parser_checkpoint: false`, `resize_history: false`, `display: null`, plus optional `projection` installed via `server.publish_projection(revision, cursor, json_bytes)`.
- **`GET /events`:** `text/event-stream` SSE feed. Accepts optional `Last-Event-ID: <cursor>` (returns `409 Conflict` for foreign/future cursors). Emits `snapshot` (on fresh connect), `output` (raw byte array + cursor ID), `exit` (natural EOF), and `resync` (before closing on history gap, slow viewer, or frame limit). Closes after `stream_lifetime` (default `60 s`); clients must reconnect explicitly.
- **Default `Config` limits:** `clients: 16`, `header_bytes: 8,192`, `frame_bytes: 256 KiB`, `projection_bytes: 64 KiB`, `active_bytes: 1 MiB`, `scratch_bytes: 8 MiB`, `io_timeout: 2 s`, `stream_lifetime: 60 s`.

Test command:
```sh
cargo test --locked -p agent-link-http --all-features -- --test-threads=1
```
