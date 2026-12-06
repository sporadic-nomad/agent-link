# Adding an Agent

This guide adds an agent CLI to `agent-link` and `agent-link-config`, in the order the work
is done: the profile, its evidence, its model lookup, its driver and form fields, then its
tests. Only two steps start the real CLI, both on purpose: recording terminal fixtures in
[step 2](#2-record-compatibility-evidence), and the ignored live checks in
[step 6](#6-test-it).

There are two ways to add one:

- **In your application.** Implement `AgentProfile`, add it to a `ProfileRegistry` with
  `register`, and to a `DriverRegistry` with `register(Driver::new(Arc::new(profile)))`.
  Nothing in this repository changes. Model lookups aren't available this way (see
  [step 3](#3-add-a-model-lookup)).
- **As a built-in.** Add `src/agent/profiles/<id>.rs`, list it in `profiles::builtin()`, and
  add its lookup and driver choices to this repository, with tests and evidence. Every
  application then gets it.

The steps are the same. Where they differ, the step says so.

---

## 1. Write the profile

`AgentProfile` (`src/agent/profile.rs`) describes the CLI. Its methods start nothing, and
everything but `id`, `dialog` and `input_ready` has a default, so start small and add facts
as you prove them. [Writing a Custom `AgentProfile`](agents-and-delivery.md#writing-a-custom-agentprofile)
lists the terminal methods, and [Profile facts](permissions-and-probes.md#profile-facts) the
settings ones.

| Area | Methods | Notes |
| --- | --- | --- |
| Name | `id`, `display_name`, `homepage`, `launchers` | The ID is also the driver's ID (up to 47 characters). `launchers` are the programs to look for, in order |
| Terminal | `dialog`, `input_ready`, `launch`, `model_args`, `options_end`, `reset_command`, `signals` | Return `false` from `supports_managed_pty` if the CLI has no usable terminal |
| Stdio | `rpc_launch_with_options`, `rpc_overrides`, `rpc_protocol` | Build the `RpcLaunch` directly. **Never call the default `rpc_launch` from it**: they would call each other until the stack overflows. See [Native protocol](#native-protocol) |
| Model | `model_args`, `efforts`, `default_model_alias` | See [Efforts](#efforts) |
| Access | `launch`, `rpc_launch_with_options` | Map `Permissions::Unattended`, `AgentDefault` and `Custom` to the CLI's flags. See [Permission Defaults](permissions-and-probes.md#permission-defaults-permissions) |
| Sign-in | `login_check`, `sign_in_markers`, `sign_in_command` | A check is signed in when it exits 0, signed out when it fails and prints the `signed_out_marker`, and unknown otherwise. Return `None` if the CLI has no such command |
| Config folder | `config_dir_env`, `default_config_dir`, `separation_evidence` | A folder variable doesn't prove that logins move with it |
| Variables | `api_key_env`, `routing_env`, `login_storage_env`, `model_list_env`, `managed_launch_env`, `excluded_model_env`, `no_update_env` | No name is in two of the first three lists |
| Operator input | `check_user_args`, `check_user_env` | Refuse what changes access, routing or anything the launch manages. **Name the option, never its value** |
| Evidence | `compatibility` | [Step 2](#2-record-compatibility-evidence) |

- **Report an RPC override only if `rpc_launch_with_options` applies it.**
  `RpcLaunch::for_profile` refuses the others before it calls the profile. App sessions in
  `agent-link-config` need `RpcOverrides::launcher`, because the host always chooses the
  program.
- **Profile arguments first, then the model, then extra arguments, all before any `--`.**
  Override `options_end` if one of the CLI's options can take `--` as its value.
- **A profile that wraps another must pass on `leaves_dialog_to_user`**, and every fact it
  wants to keep. Wrapping or replacing a built-in doesn't inherit its evidence.

### Native protocol

`rpc_protocol()` declares which native protocol the stdio launch speaks:
`RpcProtocol::CodexAppServer`, `Acp`, `ClaudeStreamJson` or `PiRpc`. The
[session facade](sessions.md) reads it to choose the adapter, and refuses a profile that
returns `None` (the default) before starting anything, as it does `cursor`.

- **Declare one only if the launch speaks that protocol on stdio as soon as it starts.**
  The facade checks nothing about the launch; one that doesn't speak it fails the
  handshake.
- **It's a declaration, not evidence** that an installed CLI speaks the protocol. Record
  evidence in `compatibility()` ([step 2](#2-record-compatibility-evidence)).
- For a profile whose ID is `claude`, the facade starts `claude::launch_with_options`, and
  for one whose ID is `pi`, `pi::launch_with_options`, not the profile's own launch. Any
  other ID gets its own `rpc_launch_with_options`. A `PiRpc` launch must not choose a
  session (`--continue`, `--session` and the like): the facade resumes with
  `--session <id>` itself.

### Efforts

`efforts()` lists the efforts (`ModelChoice::effort`) that the profile's launches accept, in
the order to show them.

- **It's empty by default, and empty doesn't mean that every effort is refused.** A profile
  whose `model_args` accepts any name still has an empty list. The registry offers no effort
  for it unless the host sets them with `Driver::with_efforts`.
- **For a built-in, `efforts()` is the only place to add an effort name.** Built-in launch
  checks, model arguments and the registry all read this one list.
- List only names that `model_args` or the RPC launch really accept. A model may support
  fewer.

---

## 2. Record compatibility evidence

`compatibility()` returns a `Compatibility`: whether the terminal, stdio launch and sign-in
check are supported, and `evidence`, a list of records. Each record names one operation, how
it was shown (`Declaration`, `Negotiated`, `SyntheticFixture`, `CapturedTerminal`,
`CapturedTranscript` or `LiveCheck`), the CLI version and platform if known, and its source.
See [Profile Compatibility Metadata](permissions-and-probes.md#profile-compatibility-metadata-compatibility).

- **A profile with no evidence counts as untested.** Its driver's `untested` is `true`, and
  a settings UI should say so. Evidence covers only what it records, so `untested: false`
  doesn't mean that everything was tested.
- **Record only what you measured**, with the CLI version you measured it on. A help page is
  a `Declaration`, not a `LiveCheck`.
- **Terminal fixtures:** record startup, dialogs and the composer with
  `cargo run --example capture` and sanitize them before you commit them. **This starts the
  real CLI**, signed in with a real account, and it can write the CLI's own files, so run
  it only on purpose, in an isolated environment, as for live checks. See
  [Recording & Sanitizing PTY Fixtures](recipes-and-troubleshooting.md#recipe-recording--sanitizing-pty-fixtures-examplescapturers).
- **Separate accounts** need `separation_evidence`: a passing test that two config folders
  keep separate logins, on this operating system and architecture. Without one, the driver
  offers no extra accounts.
- Built-ins keep longer records in this manual, such as
  [Agent launch evidence](agent-launch-validation.md), and link them from the evidence's
  `source`.

---

## 3. Add a model lookup

`probe::probe_models` asks an agent which models it offers, **without sending a prompt,
starting a conversation or signing in**. See
[Looking Up Models](permissions-and-probes.md#looking-up-models-probe_models).

- **Built-in:** add the profile's ID to `method` in `src/probe/models.rs`. Most CLIs fit
  `Method::List`: the arguments that print the list, a parser in `src/probe/models/parse.rs`,
  and any variables the command needs. **Add only options that a live test has shown to
  work**, and record that test.
- **In your application:** there's no hook, so the lookup returns `ModelSource::Fallback`
  with an empty list. Use the agent's default model, or let the operator type one.
- Report only what the CLI reports. `efforts` is `None` if it doesn't say, and an empty list
  if it says that there are none.
- If the CLI's list has an entry that only means its default model, return it from
  `default_model_alias`. If other variables change the list, return them from
  `model_list_env`, so hosts can key cached lists by them.

---

## 4. Register the driver and its fields

`agent-link-config`'s `DriverRegistry` turns profiles into `DriverDescriptor`s, which is
everything a settings UI needs to know about an agent. See
[Drivers](workspace-crates.md#drivers).

```rust
use std::sync::Arc;
use agent_link_config::{Driver, DriverRegistry, FieldDescriptor, FieldTarget};

let mut drivers = DriverRegistry::builtin();
drivers.register(
    Driver::new(Arc::new(MyProfile))
        .with_version_line("my-agent ", "")
        .with_field(
            FieldDescriptor::password("api_key", "API key", FieldTarget::environment("MY_AGENT_API_KEY"))
                .with_description("Leave blank to use the agent's own sign-in."),
        ),
)?;
```

- **The registry finds out what the agent supports by building launches**, with full access,
  through the same builders that real launches use. Nothing is started. A transport, model or
  effort is offered only if its launch builds. If the profile refuses the sample model
  `model`, set another with `with_sample_model` (for example `provider/model`).
- **`with_version_line`** gives the literal text around the three dotted numbers in the
  CLI's version line. Without one, the installed version isn't known, and anything that
  needs a version (such as extra accounts) isn't offered.
- **`without_terminal`** is for an agent that runs only over stdio, and
  **`without_terminal_model`** for one whose terminal model arguments haven't been tested.
  **`untested`** marks the agent as untested, whatever its evidence.
- **`with_efforts`** replaces the profile's efforts. List only tested ones.
- **Registration fails** (`DriverError`) for an invalid or repeated ID, or an invalid field.
  A built-in's choices go in `Driver::builtin` in `config/src/driver.rs`.

### Form fields

A `FieldDescriptor` is one setting of the driver's own, beyond the program, config folder,
model, effort and extra arguments that every agent has. See
[Form Fields](workspace-crates.md#form-fields) for every rule.

| Kind | Constructor | Shown as |
| --- | --- | --- |
| Text | `FieldDescriptor::text` | A text box |
| Whole number in a range | `FieldDescriptor::integer` | A text box that accepts only those numbers |
| Password | `FieldDescriptor::password` | A hidden text box. Always a secret |
| Select | `FieldDescriptor::select` | A list of `SelectOption`s |
| Switch | `FieldDescriptor::switch` | A switch. Off adds nothing |

- **Each field says where its value goes:** `FieldTarget::argument("--option")` or
  `FieldTarget::environment("NAME")`. A blank field adds nothing to a launch.
- `secret()`, `routing()` and `reserving_env(...)` mark what the value is. A field that sets
  one of the profile's `api_key_env` variables must be a secret, and one that sets a
  `routing_env` variable becomes routing.
- `visible_when` only changes the form. Saved values are always used.
- Registration refuses targets that the launch manages, and anything that
  `check_user_args` or `check_user_env` refuses.

### MCP servers

An agent gets MCP servers only where its profile maps them. `AgentProfile::mcp_backend`
takes a `ToolTransport` (`Pty` or `Rpc`) and returns an `McpBackend`, or `None` (the
default), which means no MCP there. Return one only for a transport where a test showed
that the agent uses it. See [Application CLI and MCP Tools](application-tools.md) for each
mapping.

| `McpBackend` | How the agent gets its servers |
| --- | --- |
| `Codex` | `-c mcp_servers.<name>=...` options. Values are only in the agent's environment |
| `Claude` | A private JSON file, passed with `--mcp-config` |
| `Pi` | A private `--extension` that registers each server |
| `Acp` | `mcpServers` in each ACP session request. HTTP servers need the agent to advertise `mcpCapabilities.http`. Never on terminals |

The registry sets each transport's `mcp` from this, and a settings UI offers MCP only where
it's `true`.

- **Shared limits** apply to every agent, and a save that breaks one is refused: at most
  `MAX_TOOLS` (64) servers in a launch, `MAX_CONFIGURATION_BYTES` (64 KiB) of their text,
  `MAX_MCP_NAME_BYTES` per name, `MAX_MCP_ARGS` arguments and `MAX_NAMED_VALUES`
  variables or headers per server, absolute programs and exact URLs.
- **Each backend's own rules** are in `AgentTools::check_backend`, which creates no files.
  Claude and Pi refuse `${`, Pi also refuses values that it would expand and names that
  differ only in `-` and `_`, and Codex refuses two servers that give one variable different
  values. `agent-link-config` also refuses a Codex server variable that the launch, the
  instance or a driver field decides. **A conflict never stops a save.** The
  instance's snapshot has an `mcp_conflict` error that names the servers, and only its app
  sessions and terminals fail until one is turned off for it or changed. Rules that need a
  secret value are checked again at launch (`MaterializeError::McpConflict`), which names
  only the servers.
- **Only app sessions and terminals get servers.** Version and status checks, model lookups
  and sign-ins never do, so a conflict never stops them.
- **The launch owns the private files.** Keep the `RpcSpawn`, or a terminal's `LaunchPlan`,
  until the agent's process has ended. The files are removed after that.
- **A new backend** is a change to `agent-link` (`src/tools/`), not to a profile.

Test a new mapping in `tests/tool_attachments.rs` (the arguments and files that it
produces, and its own rules), and its settings in `config/tests/mcp.rs` and
`config/tests/drivers.rs` (where `mcp` is offered).

---

## 5. No UI changes for supported field types

A settings UI built on `agent-link-config` reads everything from `DriverDescriptor` and the
settings snapshot: the agent's name, transports, models, efforts, sign-in, accounts,
`untested` and fields. **An agent whose fields use only the five kinds above needs no UI
code.** It appears in the agent list once it's registered. A UI should show a generic icon
for an agent it has no icon for.

A new kind of field, or a fact the descriptor doesn't carry, is a change to
`agent-link-config`'s contract (and to its JSON examples in `config/tests/fixtures/contract/`),
and then to each UI.

---

## 6. Test it

Run tests one at a time (`-- --test-threads=1`) on macOS, where parallel `openpty` calls can
fail. See [Testing Conventions](recipes-and-troubleshooting.md#testing-conventions).

| What | Where | Checks |
| --- | --- | --- |
| Launch arguments and variables | `tests/profiles_launch.rs` | Every permission mode, model and effort, extra arguments, refused input. Never starts the CLI |
| Terminal screens | `tests/profiles_fixtures.rs`, `tests/screen_fixtures.rs` | Dialogs, readiness and pending input against recorded fixtures |
| Evidence | `tests/compatibility.rs` | Each record's version, operation and source |
| Model lookup | `src/probe/models/tests.rs` | The arguments and variables, and the parser on recorded output, through a stub program |
| Sign-in check | `tests/probe_agents.rs` | Signed in, signed out and unknown, through a stub program |
| Driver and fields | `config/tests/drivers.rs`, `config/tests/contract.rs` | The descriptor, its transports, efforts and fields, and the settings JSON |
| MCP | `tests/tool_attachments.rs`, `config/tests/mcp.rs` | What each backend gets and refuses, and which transports offer it |
| Protocol | `tests/support/fake_agent/` | A scripted stand-in for the CLI (`test-support` feature) |
| Native protocol | `src/session/tests.rs`, `tests/session_facade.rs` | Each built-in's `rpc_protocol` and `profile_launch`, and the session facade's scenarios through a profile's own launch with the fake agent's session peer |
| Live checks | `tests/*_live.rs`, `#[ignore]` | The real CLI. **These use real accounts and can write the CLI's own files**, so run them only on purpose, in an isolated environment |

Then run the routine checks from the repository's root:

```bash
python3 scripts/check.py --skip-tests   # format, Clippy with -D warnings, rustdoc
python3 scripts/check_docs.py           # this manual's links
python3 scripts/check.py                # every test that isn't live
```

Add the agent to [CHANGELOG.md](../CHANGELOG.md), and to this manual's tables that list the
built-ins.
