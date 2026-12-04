# agent-link-config

Agent settings for applications built on
[`agent-link`](https://github.com/sporadic-nomad/agent-link). The crate manages saved
settings and versioned secrets, resolves launch choices and prepares the selected process.

- **`DriverRegistry`** describes the six built-in agents and any that the host adds: what
  each one supports in app sessions and terminals, how to sign in, whether extra accounts
  are possible, and its own form fields. A settings UI can show all of this without
  knowing the agent. Most of it comes from the agent's `agent-link` profile.
- **`StatusCoordinator`** runs status and model checks on three synchronous workers. Call `start` at host startup, `refresh` for a manual refresh, `before_launch` before an ordinary launch, and `new_account_version` before creating an extra account. The repository saves model results and failures.
- **`SnapshotPublisher`** builds the versioned JSON snapshot that a settings UI shows. Pass
  it `StatusCoordinator::observe`, which reads the settings and their current checks
  together. It never includes the value of a secret that it knows about. **A plain value
  in a field that this version doesn't know is shown, so never log a snapshot.** That's a
  deliberate decision for v1.
  `tests/fixtures/contract/` has an exact example of every variant of each request,
  response and error.
- **`Host`** checks the application's roles, accounts folder and secret store at startup.
  The application chooses all of them, and this crate has no roles of its own.
- **`SettingsStore`** loads the settings from the application's own storage, which
  implements `SettingsRepository`. It saves the defaults on a first start, and upgrades
  settings from older releases. Settings that are damaged, or from a newer release, are
  locked and never replaced.
- **`SettingsStore::mutate`** makes one change, given as JSON, and saves it only if the
  settings haven't changed in the meantime. It also creates the private folder of each new
  account. Secret changes use the repository journal and the host's chosen backend.
  Enable the optional `keychain` feature for macOS Keychain. A plaintext store requires
  an explicitly configured private directory. Call `start_secret_recovery()` at startup
  to reclaim versions left by interrupted saves. Removing a secret can commit while the
  worker is busy. An unsupported backend leaves retired references journaled for later cleanup.
- **`resolve`** takes loaded settings, a role or explicit instance, a transport, ordered
  overrides and known status by instance. Its result exposes a redacted command preview,
  a persistable launch record, a conversation binding and a launch fingerprint. It needs
  no secret store, filesystem or running CLI. Use `resolve_pinned` with the original target
  and overrides to continue a conversation after role reassignment.
- **`SettingsStore::materialize`** takes one resolution, action and launch context. It
  checks the account folder and version decision, reads its secrets and finds the program
  on the launch PATH. An extra account, and an OpenCode app session, only start the file
  whose version was checked (`LaunchStatus::checked_program`). Hand its RPC or direct PTY spec to the corresponding adapter. For a
  status or model check, consume the prepared check with `run()`.
- **`account_decision`** decides which CLI versions allow extra accounts, using the
  profile's test results. It never affects main accounts.

```rust
use agent_link_config::{DriverRegistry, Transport};

let drivers = DriverRegistry::builtin();
let claude = drivers.get("claude").expect("a built-in driver");
let app_session = claude.transport(Transport::AppSession).expect("available");
assert!(app_session.model && app_session.extra_args);
assert_eq!(claude.fields[0].key, "auto_compact_window");
```

To add an agent, implement `agent_link::agent::AgentProfile` for it. Then register a
`Driver` with any `FieldDescriptor`s it needs. This crate's errors never repeat the host's
labels, paths, values or invalid IDs, and `Debug` output hides saved values. **Serde's
errors can repeat values, even secrets.** If you read any of these types yourself, never
log or return its errors.

The crate needs Rust 1.85 and uses `agent-link`'s `probe-models` feature for profile launches, RPC and probes. **It can't be
published until an `agent-link` release has the APIs it uses**, so use a path or Git
dependency for now:

```toml
agent-link-config = { path = "../agent-link/config" }
```

The [manual](https://github.com/sporadic-nomad/agent-link/blob/main/docs/workspace-crates.md#agent-link-config-config)
has the full rules. To run the tests from the repository root:

```sh
cargo test --locked -p agent-link-config --all-features -- --test-threads=1
```

Those tests compare the JSON examples and never change them. After a change to the
contract that was agreed, update them, then check the diff and update every UI that uses
them:

```sh
UPDATE_CONTRACT=1 cargo test --locked -p agent-link-config --all-features --test contract -- --test-threads=1
```

Licensed under the MIT License.
