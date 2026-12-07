# Workspace Companion Crates (`config`, `supervisor`, `daemon`, `http`)

Alongside the core `agent-link` crate, the repository workspace includes four companion crates:
- `agent-link-config` (`config/`), which provides host settings for `agent-link` 0.5
- `agent-link-supervisor` (`supervisor/`), `agent-link-daemon` (`daemon/`) and `agent-link-http` (`http/`), which are **unpublished** (`publish = false`)

They are excluded from the published `agent-link` package on crates.io and do not add dependencies (such as SQLite or HTTP parsers), async runtimes, or modified `Drop` behavior to `agent-link`. Default Cargo commands at the repository root select `agent-link` only; pass `-p <crate>` to build or test them.

**Prev:** [Async & Presentation](async-and-presentation.md) · **Next:** [Recipes & Troubleshooting](recipes-and-troubleshooting.md)

---

## `agent-link-config` (`config/`)

Agent settings for a host application. For now, it describes agents, checks the host's configuration, and loads and changes the saved settings. It stores versioned secrets and resolves launch settings without starting a process.

```toml
[dependencies]
agent-link-config = "0.2"
```

### Drivers

`DriverRegistry::builtin()` describes the six built-in agents, and `register` adds the host's own. `builtin_wrapped` passes each built-in profile through a function first and keeps its version line and fields; live validation tests use it to add evidence. A driver ID can have up to 47 characters, which leaves room for the suffix of an extra account's ID, and can be registered only once. It can't end like an account's ID (`_` and 16 hex digits), so an account can never take its place. **Facts come from the [profile](permissions-and-probes.md#profile-facts).** The registry builds launches with full access, using `RpcLaunch::for_profile` and `DirectLaunchBuilder`. It offers only the transports, models and efforts that they accept. Nothing is started. **No extra arguments are tried:** terminals always offer them, and app sessions need `RpcOverrides::extra_args`.

| Agent | App sessions | Terminals |
| --- | --- | --- |
| Claude, Codex, Pi | model, effort, extra arguments | model, effort, extra arguments |
| OpenCode, Antigravity | extra arguments | extra arguments |
| Cursor (untested) | not available | extra arguments |

- **App sessions need `RpcOverrides::launcher`**, because hosts always choose the program. The other controls need their own override.
- **OpenCode's terminals don't offer a model.** The profile's `-m` comes from 1.18.21's help. In 2.4.2's help, only the `mini` and `run` subcommands have it, and terminals use neither. The profile's own terminal launches still add `-m` if a model is chosen, and what 2.4.2 does with it hasn't been tested.
- **Codex app sessions use the launch's model and effort only in new threads.** A resumed thread keeps its saved ones (0.172.0). The host must also send them in its thread parameters, which hasn't been tested live.
- **Offering a model or effort doesn't mean that the CLI was seen to use it.** Claude's, Codex's and Pi's options come from the help or source of versions 2.1.327, 0.170.0 and 1.5.2, and the tests check only the arguments. Some were also [tested live](agent-launch-validation.md#models-and-efforts), and counted only when the agent itself reported what it used:

  | Agent and version | App session | Terminal |
  | --- | --- | --- |
  | Claude 2.1.337 | model and effort `not-reported` | model `matched`, effort `not-reported` |
  | Codex 0.172.0 | model and effort `matched`, in new threads only (see above) | model and effort `not-reported` |
  | Pi 1.7.0 | model `matched`, effort not confirmed (a recheck found no model the provider accepted) | not checked: Pi's first screen said that an update was available, so the terminal was closed |

  No control gave `different`, so none was turned off, and the developer decided that the `not-reported` ones stay on. `not-reported` doesn't mean that a choice is ignored, only that the agent didn't show it.
- **Efforts** come from `AgentProfile::efforts`, or from `Driver::with_efforts` if the host sets its own. Each transport leaves out any that its launches refuse. The model itself may support fewer.
- **`untested`** is set if the host says so, or if the profile's `compatibility()` has no evidence. Evidence covers only what it records, so `false` doesn't mean that everything was tested.
- **If a profile refuses the model name `model`**, for example because it needs `provider/model`, set another one to try with `Driver::with_sample_model`.
- **A profile can't say that it has no terminal,** because the default `launch()` always works. Use `Driver::without_terminal` for an agent that only runs over stdio.
- **`AgentProfile::default_config_dir`** is the folder that the main account uses if none is chosen. It's used to stop an extra account from sharing that folder, **so set it for every agent that can have extra accounts.** Claude, Codex and Pi have one.
- **`mcp`** is set where the profile maps MCP for that transport: Claude, Codex and Pi in app sessions and terminals, and OpenCode in app sessions only. Cursor, Antigravity and custom profiles without a mapping have none.
- **`accounts`** means that the profile has a config folder variable and a passing [separation test](permissions-and-probes.md#profile-facts) on this operating system and architecture. Only Claude and Codex have one, on macOS arm64. The installed version must be allowed too. See [Extra Accounts](#extra-accounts).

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

### Saved Settings

All settings are one JSON document (`AgentSettings`) in one row, next to its revision. **The host stores the row** by implementing `SettingsRepository`, and never reads the JSON. Each write is one transaction that checks the revision, so engines that share the row can't overwrite each other's changes. `SettingsStore::load` reads it. Repository calls can block. To look for another engine's changes, use `revision()`. By default, it reads the whole row, so implement it if the store can read only the revision.

| The row | What a load does |
| --- | --- |
| There isn't one | Saves the defaults as revision 1. Each driver gets a built-in instance, with the driver's ID, and no role is assigned |
| It's from this release | Only reads it |
| It's from an older release | Applies each upgrade step in order, checks the result, and saves it once. If it isn't valid, the settings are locked. Version 2 joined each instance's `model` and `model_options` into `model_choice`. Version 1 settings keep both values, and anything that version 1 doesn't allow still locks. Version 3 saves each secret reference's `store`. Older references get `null`, because their store isn't known, so any store of their kind can still read and delete them. Version 4 preserves MCP data as saved and reports conflicts with attachment rules on affected instances so those settings can be repaired |
| It isn't JSON, isn't valid, or is from a newer release | Returns `LockedSettings`: the schema version if it can be read, the revision and the reason. **Nothing is saved, so don't change secrets or launch agents either** |
| It can't be read | Returns an error. **It's never treated as a first start** |

- **If another engine saves first,** its row is read instead. After three conflicts in one load and one more read, it's `LoadError::Contended`.
- **If nobody knows whether a save worked,** the row is read once more. The save is never sent again. If the row still needs it, the result is `LoadError::UnknownResult`. Return `CommitOutcome::Unknown` for this. A `RepositoryError` after a write means that nothing was saved.
- **After any unknown save,** compare the row's revision with the one that the save expected. For a first save, that's 0, and no row counts as 0 too. The same revision proves nothing, because the save may still happen. If it's exactly 1 more, the save worked only if the JSON is exactly the same. If it's higher, something that only this save could add, such as a new account's random ID, proves that it worked. **If that's missing, it proves nothing.** Unless it's certain that nothing was saved, keep whatever the save needs. **Always keep a new account's folder**, because another engine may have chosen it too.
- **Nothing is lost.** Settings for unknown drivers and fields are kept, and `AgentInstanceConfig::driver` returns `None` for an unknown driver, so that instance is unavailable. A document is locked if saving it would change it, for example because a key is repeated or a field is missing or unknown. Only fields in `driver_fields` can be unknown. Numbers are kept as 64-bit integers or floats, so others are rounded.
- **A newly registered driver** gets its built-in instance when the settings are loaded, and `LoadedSettings::Ready` lists it in `added`. `SettingsStore::json_to_save` checks a change and returns the text to save. It leaves out each added instance until it changes or a saved role uses it. So new drivers can't put other changes over a limit, and a full document still loads. **Never save any other text.**
- **Roles:** use `AgentSettings::instance_for`. It returns the assigned instance or the host's default. A role that follows another one uses its current instance. Saved roles that the host doesn't have are kept.
- **Secrets:** a `StoredValue` is either a plain value or a `SecretRef`, so a secret entry has no place for its value. Each reference has the secret's ID and its store.
- **MCP servers** have a random ID (`mcp_` and 16 hex digits) that never changes. Agents see their `display_name`. Each instance can turn any of them off for itself in `disabled_mcp_servers`.

`AgentSettings::check` has the rules for the whole document, and every load, upgrade and save uses them. The limits include their exact value:

| What | Rule |
| --- | --- |
| Document | Up to 1 MiB of JSON, 100 instances and 64 MCP servers |
| Any text | Up to 32 KiB, without NUL. In a driver's field, other JSON is measured without spaces, and can have up to 100 lists or objects inside each other. Only variable and header values, arguments for MCP servers, and text in unknown fields can be blank |
| IDs | Roles, instances, MCP servers, secrets and field keys match `^[a-z][a-z0-9_-]{0,63}$`. Driver IDs can have up to 47 characters |
| Instance | Its ID is its driver's, or an extra account's: its driver's ID, `_` and 16 lowercase hex digits |
| Program | One executable name without spaces, or an absolute path. Spaces in a path are part of it, because launches never split it |
| Config folder | An absolute path that isn't a root. Extra accounts need one, and two instances of one driver can't have the same one. Files aren't checked |
| Color | `#` and six hex digits |
| Models | `model_choice` is `null`, or has a model and its effort, which can be `null`. Both must be there. Custom models can't be repeated |
| Variables | Up to 100 for each instance. Names match `^[A-Za-z_][A-Za-z0-9_]*$` and can't be repeated. **Only Windows ignores case in names.** Values are text or secrets |
| Driver fields | Any JSON or a secret, whether or not the field is known |
| Roles | The instance must be in the document. This includes roles that the host doesn't have |
| MCP | Variables follow the rules above, without a limit for each server. Header names and values are one line. An instance can only turn off a server that exists |

`AgentSettings::check` and `SettingsStore::json_to_save` check the saved document rules. Use `SettingsStore::mutate` to apply the shared attachment rules to an MCP server edit.

**These rules also lock saved settings, so each one needs only the document.** Any change to the saved format or to one of these rules, **stricter or looser**, needs a new schema version and an upgrade step, which can do nothing. After a looser rule without one, an older release would lock valid settings as if they were damaged.

**A driver's own rules never lock settings.** They can change in any release, and so can a host's own drivers. Registering a driver that was unknown can't lock settings either. `AgentInstanceConfig` has these checks. Nothing is known about an unknown driver, so its settings pass, but its instance is unavailable.

| Check | What it refuses (`DriverProblem`) |
| --- | --- |
| `check_variable` | Variables that `check_user_env` refuses, the config folder variable, ones that a driver's field sets or reserves, and, for extra accounts, ones that can move their login |
| `check_field` | A value that the driver's field doesn't accept, a plain value in a secret field, or a secret in any other field |
| `check_config_dir` | A config folder that the driver can't use, such as Antigravity's. The agent would use its main folder instead |
| `check_app_sessions` | An instance that can't run app sessions, such as Cursor, in a role or app session |

- **For a change,** check only the setting that's changing. Then problems can be fixed one at a time, and they never stop other changes. Also use `final_env::check_name` when a variable is added or changed, because its list can grow too. Launches with a `FinalEnv` check it again. Before changing a field, make sure that the driver has it.
- **For a launch,** there must be no `driver_problems`. It names each variable or field with a problem, but never shows its value. Terminals don't need `check_app_sessions`. Also check the arguments with `check_user_args`.
- **If a secret field has a plain value,** never show or use it. It can be replaced, cleared or moved to the secret store.

### Launch resolution

Call `resolve` with settings from a ready load, a `LaunchTarget`, a transport, a `LaunchOverrides` and current `LaunchStatus` entries keyed by instance ID. For a follow-up, call `resolve_pinned` with the original target, the same overrides and the bound instance ID. This replays selection changes even after role reassignment and rejects a conflicting explicit instance. Resolution works entirely in memory. Keep registered profiles' launch and argument mappings pure.

**A model and its effort are always one choice (`ModelChoice`).** The last choice replaces both, so an effort is never used with a model that it wasn't chosen with. Without an effort, the model uses its own default. A launch never changes an effort because of another layer. One that the model is known not to support, or that the transport doesn't accept, stops the launch. If it isn't known which efforts the model supports, the transport decides.

Changes apply in order. A different saved selection drops earlier model and server choices, including when a role and an explicit ID lead to the same instance. A missing field inherits. A null one-time field restores the instance setting, or the original target for the instance ID. If a host merges its layers first, with the last value of each field winning and the same selection rule, it can pass the result as `once` and get the same launch. An instance's own model choice and driver fields apply where the transport supports them. If the transport can't choose a model, the whole choice is left out. If only another transport accepts its effort, only the effort is left out. A saved choice that no transport offers and an unsupported explicit override both fail. An explicit empty server list selects none, and a missing one selects every server that's on for the instance. Only transports with `mcp` attach servers. Elsewhere, a nonempty list fails with `UnsupportedMcp`, and an empty one works. A listed server must exist (`MissingMcpServer`) and be on for the instance (`DisabledMcpServer`), so removing a server makes a host's saved lists that name it fail. Resolution never checks the agent's own rules, so a conflict never stops a version, status or model check or a sign-in. The snapshot shows conflicts, and app sessions and terminals check them when they're materialized. The record has the server IDs, and the launch key adds each server's settings, with secret IDs instead of values, only when there are some.

- Use `record()` for persistence and `preview()` for display. The record carries only the IDs, CLI version, model, effort, configured environment names and MCP IDs. The preview includes managed arguments and environment names. The model and effort have separate chips, but each one's `remove` is a whole choice: the model's clears it, and the effort's keeps only the model. There are none if a layer made the choice. Extra argument words and environment values stay out of both views.
- Compare the complete `ConversationBinding` before resuming history. Its account key covers exact folder text, effective credential inheritance, configured routing variables and active routing fields. An off switch has the same identity as a blank switch. Compare `launch_key()` to detect changes that require reopening a process. Before starting a launch that was resolved earlier, compare its binding with `instance_binding`, which works out the instance's current one without resolving a launch. It ignores every other setting, and fails only if the instance is missing, turned off, or has an unregistered driver. Keys use SHA-256 over named, length-prefixed components in separate versioned domains. Secret inputs use their stored references.
- For an extra account, inspect `account_decision()` and its `allows(action)` before starting anything. Show the untested warning when applicable. The result carries `peer_folders()` for a fresh filesystem check before each process, including disabled peers. A missing peer path represents the built-in instance's default in that process environment. These paths belong only to the runtime check.
- **A version only admits an extra account, or chooses an OpenCode app session's full-access setting, for the file that it came from.** Pass a check's `cli_version` and `checked_program` together in `LaunchStatus`, from the same `CheckEvidence` or `StatusResult`. `checked_program()` returns it. A `ProgramIdentity` is the file's real path after links, its size and modification time, and on Unix its device and inode.
- `set_instance_extra_args` and resolution split the saved text into shell-style words without invoking a shell or expanding variables. `#` is literal, including at the start of a word. Saves require every transport that takes extra arguments to accept a `--` separator. Both paths reserve driver field options, including joined short values such as `-n5`. Both paths check field arguments together before combining them with operator arguments in launch order. Launch errors for an invalid field combination identify its field keys. Extra arguments can still be edited or cleared while an existing field combination is invalid. `set_instance_driver_field` also checks a changed argument field with the saved extra arguments on each transport that takes both, and refuses only a conflict that needs that field. Other fields can still be edited while a saved field and the extra arguments conflict. Profiles handle their own grouped short-option syntax. A host profile can return `Error::ManagedArgument` with the static option, subcommand or configuration key for a named diagnostic. The settings editor and launch resolver use a fixed message for free-form argument errors from host profiles, including replacements supplied through `builtin_wrapped`.

### Starting an instance

Call `SettingsStore::materialize(&resolved, action, &context)` on a blocking thread before each start. The context supplies the base environment, working directory, lookup timeout and login shell. Each action performs its own program lookup. **For an extra account, a terminal, sign-in, app session or model lookup must find the file in the resolution's `checked_program`, and so must an OpenCode app session for any account.** A changed `PATH` or launcher link, a file replaced where it is, or a resolution without one gives `MaterializeError::UncheckedProgram` before anything starts. Without a checked file, it fails before reading secrets or looking anything up. A prepared model lookup checks the file again when it runs. Check the version again and resolve with the new evidence. This narrows the gap, but nothing stops the file from changing between this check and the process start, and a program that loads other files can change without it. `FindProgram`, `Version` and `Status` don't need one. Standalone discovery skips configured secrets, so its result can differ if a login script uses a secret to choose PATH. Launches require every referenced secret. Direct terminals receive its exact PATH. RPC and probes restore configured values after login-shell startup. Set required macOS `DYLD_*` values in the instance environment because the login shell can strip inherited values.

**OpenCode app sessions need the resolution's CLI version**, because the setting that gives them full access depends on it. Without one, or with one that isn't a numeric release, `materialize` fails with `MaterializeError::UnknownVersion` before reading secrets or looking anything up. The session also needs the `checked_program` from the same check, and fails with `MaterializeError::UncheckedProgram` if its lookup finds another file, for example after an upgrade or a `PATH` change, so that a 1.x version never chooses the setting for a 2.x program. Version checks accept 1.18.25's bare `1.18.25` and 2.4.2's `opencode v2.4.2`. OpenCode 1.x gets the profile's `OPENCODE_PERMISSION`. OpenCode 2.4.2 ignores that variable, so from 2.0 the session also adds this rule to the end of the `OPENCODE_CONFIG_CONTENT` that it would inherit, and keeps that config's other settings:

```json
{"action":"*","resource":"*","effect":"allow"}
```

The last matching rule wins, so it replaces earlier rules in that config, but OpenCode's agent rules and managed settings can still override it. It was [tested live](agent-launch-validation.md#opencode-sessions) with 2.4.2, only for file reads by the main session and a direct subagent. Inherited config that isn't a JSON object, or whose `permissions` isn't a list, fails with `MaterializeError::Environment`, which never has its value. Startup files can't change the merged value, because the final environment step sets it again. The app session's preview lists `OPENCODE_CONFIG_CONTENT` when the version needs it. **OpenCode terminals still only get `OPENCODE_PERMISSION`**, so on 2.x the operator answers their permission prompts.

**MCP servers:** an app session or terminal checks the selected servers against the shared attachment rules before reading secrets. It then reads their secret values, refuses an empty one with `SecretError::Missing`, and checks the shared limits and the agent's own rules with the values (`MaterializeError::McpConflict`, which names only the servers). Claude and Pi refuse `${`, Pi also refuses names that differ only in `-` and `_` and values that it would expand, and Codex refuses two servers that give one variable different values. Codex passes a stdio server's variables in its own environment, so a server can't set one that the launch decides: `PATH`, the home or config folder, a login, key or route variable, one that every launch sets, one that the profile refuses, one that a login shell manages (`final_env::check_name`, such as `UID`), one that the instance sets or removes, or one that its driver's fields reserve, even while the field is blank. The conflict names every server that breaks a rule alone or with any other one. Reading stops at the first secret over 32 KiB, or that takes the total with the servers' other text over `MAX_CONFIGURATION_BYTES`, and the conflict names its server. A profile's operands after its own `--` stay after the tool options. Then it attaches them: Claude and Pi get a private file, Codex gets `-c mcp_servers.<name>=...` overrides with values only in the environment, and OpenCode sends them with each ACP session. **The spawn or the terminal's launch plan owns the files, so keep it until the process ends.** `ToolFiles` means that they couldn't be written. Other actions never read MCP secrets.

Use the returned RPC spawn for a session. For a terminal, pass the direct spec and optional agent to the corresponding PTY API and keep its launch plan until exit. Sign-in always uses the plain PTY. Pass `TerminalTrust::AnswerAll` to apply supported trust flags and steer startup dialogs. `LeaveTrust` uses the profile's trust-leaving copy when available. `LeaveAll` is the default.

Claude inherits provider-specific model aliases, subagent defaults and thinking settings when credential inheritance is enabled. An explicit main model suppresses `CLAUDE_CODE_EXTRA_BODY`, which can replace request fields. An explicit effort also suppresses conflicting effort and thinking variables. Model lookups use the instance inheritance setting with no explicit choice. [Claude model aliases](https://code.claude.com/docs/en/model-config#environment-variables), [Claude environment variables](https://code.claude.com/docs/en/env-vars).

For `Version`, `Status` and `Models`, call the prepared check's `run()`. A status check rechecks the live account folder and observed version before it starts a second command. For an extra account, that command also only runs if the file is still the one whose version it read. Replace cached version evidence with `StatusResult::cli_version`, `checked_program` and `blocked`, even when the version is unreadable or login was skipped. `checked_program` is `None` if the file changed during the check, or can't be read. For independent version checks, pass the report from `probe_profile_guarded` to `DriverDescriptor::cli_version` and discard the raw output. Register a custom driver's whole-line format with `Driver::with_version_line(prefix, suffix)` around its three numeric components. A missing format or ambiguous output gives an unknown version. The host refreshes stale or blocking observations before resolving an ordinary action.

### Status and model checks

Construct one `StatusCoordinator::new` per engine with its settings store, launch context, monotonic clock and change callback. Construction starts three idle workers, which also run `new_account_version` (see *Settings Snapshots*). Call `start` at startup, `settings_changed` after discovering a save, and `refresh` on manual refresh. `reconcile(old, new)` reports presentation edits, affected launches and enabled instances that need checks. Use `reconcile_with_drivers(old, new, drivers)` with a custom registry. Changing another account’s folder requests a status check for affected extra accounts. Only enabled, supported MCP connections affect launch identity.

A status check or model lookup uses the terminal's settings if they work there, and otherwise the app session's. Settings that only one transport accepts don't stop it.

Ordinary launches call `before_launch` on a blocking thread. Unknown, potentially blocking and over-30-second-old observations trigger a status check. The caller waits only for status and queue time. A nonzero version exit alone leaves availability unknown. A missing executable or confirmed start failure blocks, as do an invalid account folder and a current separation block. Being signed out blocks only an extra account with inheritance off and no configured key or provider setting. Use `check_before_launch` for actions such as sign-in that can remedy a block.

When the final `/bin/sh` runs as zsh or ksh, a failed `exec` can exit without a failure marker. Bash can also omit the marker when a shell function shadows its `shopt` builtin. The probe reports an unmarked failure as inconclusive. A temporary settings or secret error during a check also leaves ordinary launch admission open. Materialization still enforces the current folder and credentials.

Give each sign-in PTY a `SignInTicket` from `sign_in`. Pass it once to `sign_in_exited` with the exit code or `None` on cancellation. Each exit requests a fresh status generation. Exit zero requests models after a signed-in or inconclusive sign-in check. A failed exit preserves earlier outstanding lookup requests. A settings read failure pauses work and preserves pending triggers, until one of the host's own calls reads the settings. Work that's already running never resumes it. Publish a snapshot after `sign_in_exited`. Otherwise, if the new check is withdrawn, nothing says so. Manual, sign-in and automatic requests can overlap. A signed-out result clears the sign-in request alone. An inconclusive program search, temporary secret or settings error, or status worker failure lets an admitted lookup finish. If there is no lookup, the next requested status check picks up the outstanding requests.

Implement both `SettingsRepository` model-cache operations. In one transaction, compare the settings revision and the previously read cache row before replacing the row, including when that row was absent. Compare the decoded row so a row read from a newer format still matches when its JSON contains extra fields. Return `Conflict` if either changed. If a conflict yields the same previous row at the same revision, the coordinator reports a cache error and stops the lookup. Store the complete `StoredModelCache` including typed failures. A snapshot can match its fingerprint to `CheckedStatus::model_fingerprint`. Model identity uses the canonical executable, launch settings and last readable version. It also has the values of the provider credential, routing and login variables that the instance inherits from the engine's environment, and of the profile's `model_list_env` variables, such as OpenCode's `OPENCODE_CONFIG_CONTENT`, so engines with other credentials or config never share a list. It has the login shell too, because its startup files can export other credentials. On Unix, `StatusCoordinator::new` chooses the process's login shell once for a context without one, and its checks and lookups all run that shell. Only a digest of them is saved. Older fingerprints that included the shell PATH or host working directory are refreshed once. A queued lookup retains the version that admitted its account, with the file that it came from. If the lookup finds another file, it counts as an executable mismatch. An outstanding lookup for a newly observed version keeps that fingerprint across an inconclusive recheck. A fresh unreadable version still governs account separation. Two consecutive executable mismatches end a lookup with a typed discovery failure. A first observation of a shared row sends a Models notice. An automatic lookup can adopt a competing matching row. A current manual or sign-in lookup retries its compare-and-save against that row. Manual refresh requests a new lookup and shares one already in progress. Lookups have a 30-second budget from the start of work, independent of queue time. OS teardown may take additional time.

Callbacks receive an instance ID and the kind of completed change. They run outside coordinator locks. Keep callbacks short so workers can accept the next action. Shutdown wakes launch waiters and drops queued work. Running actions discard obsolete completions. No model timer or async runtime is required.

### Settings Snapshots

A settings UI needs only one value, `AgentSettingsSnapshot`. Create one `SnapshotPublisher` for each service, and publish every snapshot with it, including the ones in responses to changes:

```rust,ignore
let publisher = SnapshotPublisher::new()?;
let snapshot = publisher.publish(store.host(), || coordinator.observe())?;
```

- **`version` puts snapshots in order.** `epoch` is random for each publisher, and versions with different epochs can't be compared. `seq` increases only when the rest of the snapshot changes. `revision` is only for `expected_revision` in a change.
- **The whole read belongs in the callback.** Only one read runs at a time, so an older read can't get a newer `seq`. `observe` reads the settings and checks together, so they always have the same revision. It reads saved model results afterwards, and the snapshot uses one only if it matches the status's fingerprint. If one of those reads fails, the last result that the engine read or saved is used if it still matches. It can block. A callback from the coordinator can publish, because callbacks run outside its locks.
- **`observe` requests no checks, but it can restart some**, as `settings_changed` does. Another engine's change restarts the affected ones. After settings couldn't be read or were locked, the host's first successful read can recheck every enabled instance, even at the same revision. **Only the host's own calls can do that.** Withdrawn work that's still running doesn't read the settings.
- **Notifications cover the end of work, not its start.** After a refresh, return a new snapshot. If a snapshot showed a check or model lookup as queued or running, a notification is always sent when it ends, unless its instance is turned off or removed, which changes the revision. It's `Status` for a check or a cancelled lookup, and otherwise `Models`, even if the lookup reused a saved result. Reusing an unchanged result otherwise sends nothing. If the settings can't be read or are locked, all unfinished work is withdrawn, its results no longer count, and each instance whose work was shown gets `Withdrawn`. That work stays paused until the host reads the settings, so `Status` always means that a check finished. **If `observe` fails to load the settings, or you get `Withdrawn`, publish again with a limited retry, and never straight away after `Withdrawn`.** Use one limit for both. Each success can restart the checks, so only `Status` should reset it, even if its own publish fails. If a model result couldn't be read and there's no matching earlier one, nothing is sent when reads work again, so the host must publish again.
- **Locked settings** give only `version`, `revision` and the reason in `lock`. Settings that can't be loaded give an `ObserveError` instead.
- **Secrets are only `{ "kind": "secret", "has_value": ... }`**, without their IDs. Each of the driver's secret fields is listed, even without a value, and one that was saved as a plain value is shown in the same way. Nothing says whether a field that the driver doesn't have is a secret, so one saved as a plain value is shown. **That value could be a secret. Showing it is a deliberate decision for v1, not a bug.** This includes every field of an unknown driver. These fields can't be edited, and their values are never in previews, errors or `Debug` output. **Extra arguments and other plain values are there for their editors, so never log a snapshot.**
- **States:** `unavailable` (unknown driver), `disabled`, `checking` (no result yet), `missing`, `error` (something stops launches), `warning` (it can be used, but something needs attention or isn't known) and `ready`, in that order. A new check keeps the last state, and `checking` says that it's running. `installed` and `signed_in` can be `null`. An agent that can't say if it's signed in isn't a warning, and neither is a failed model lookup.
- **Extra accounts** have an `account` decision. Until a check finishes, or if its program is missing, it's `unknown`. After any other check without a version, it's `blocked`. If it's `blocked`, its reason is about its version or folder, and can be that its folder is shared, or that one of the profile's `shared_login_dirs` exists in the inherited home (`shared_login`), such as Claude's Anthropic profiles, which every config folder reads. That blocks every extra account of the driver, as a shared folder does, before each process, and never a main account. `CreateInstance` refuses a new account then too, with `MutationError::AccountFolder(SharedLogin)`, or `HomeUnknown` without an absolute home. It also refuses one whose folder would be in a shared login folder, even through a link, because creating it would create that folder. Names that don't exist yet are compared without case unless macOS reports that the disk is case-sensitive, so on other systems, an accounts folder that differs from a shared login folder only in case is refused too. Other names that a disk treats as the same, such as another Unicode normalization, aren't recognized. A driver's `new_accounts` doesn't show it, so the error is the first sign. `CheckedStatus::folder_problem` has that reason, because `MissingFolder` covers every folder problem. A host's own `CheckRunner` can return it from `folder_problem`. A driver's `new_accounts` is `blocked` only when no version could allow accounts (`no_evidence`), and `unknown` otherwise. No check in a snapshot shows what a new account's program is: even the built-in instance's check inherits the engine's keys, routing and login-storage variables, which a new account doesn't, and the login shell's startup files can choose another `PATH` with them. Offer to create an account unless it's `blocked`, and check the version again first, with `StatusCoordinator::new_account_version`. If it's `unknown`, say that the version will be checked first. Any warning about an untested version then comes only after the account has been created and checked. `new_account_version` runs in one of the three check slots, before queued checks, and checks the driver's default program without the engine's keys, routing or login-storage variables. It waits only the given time for a free slot, then leaves the queue and returns `Timeout`. A check that has started always finishes, which can take about twice the context's timeout, so nothing on the caller's way may give up sooner. Shutdown wakes it with `Stopped`.
- **Roles** show their own choice, what their default leads to, what they use now, whether that can run app sessions, and any problem.
- **Previews** are for each available transport. They have the program, the app's arguments, variable names and chips, or the reason that a launch can't be built. They come from the same builders as launches, so Claude's app session shows its persistent stream-json command. They never have extra arguments or variables' values. Send a chip's `remove` as the whole change. Disabled instances have previews too.
- **Models** have a status and a fixed error. If the profile has a `default_model_alias()`, that entry is left out, because it repeats the choice of no model, unless the instance already uses it. Claude's is `default`. **A choice always has a model**, so to choose an effort with Claude's default model, use the model `default`.
- **MCP servers** are listed, with secrets shown as `has_value` only, and `mcp_servers.available` is `true`. An instance whose enabled servers break shared attachment rules or its agent's own rules on a transport with MCP has an `mcp_conflict` error that names every such server, and its sessions and terminals fail until one is turned off for it or changed. For Codex, that includes a stdio variable that its launch, the instance or its driver's fields decide. Rules that depend on a secret value are checked only at launch. Those servers' secrets also count for `secret_wrong_store`.

`MutationResponse` has the new snapshot, and `created_instance_id`, `created_mcp_server_id` or `kept_folders` only if they have a value. Pass `MutationOutcome::created_mcp_server` to `with_created_mcp_server_id`. **Show the kept folders to the user, but never log them.** `AgentSettingsError::from_mutation` gives the code and field for a failed change. **If a change's error has a code, that change wasn't saved.** Loading the settings first may still have saved their first or upgraded document, and a failed new account can leave its folder. `internal` is for failures such as the app's storage, and `agent_unavailable` also means that an extra account can't be created. `None` is only for an unknown result. Return a generic server error without a code then, and also **if the change was saved but its response can't be built**. After any error without a code, the UI must reload before another save. Errors are the only responses that ignore unknown fields, so a host's API can add its own. Read a `RefreshRequest`, `{ instance_id? }`, only with `from_json`. Without an instance, it's for every enabled one. A manual refresh always requests a new model lookup.

`config/tests/fixtures/contract/` has an exact example of each request, response, error and variant. Requests can hold secrets, so they can only be read. All the other examples stay the same when they're read and written again. The platform, versions and separation evidence are fixed. Tests never change these files unless `UPDATE_CONTRACT=1` is set. Change them together with every UI that uses them.

### Changing Settings

`SettingsStore::mutate` takes a `MutationRequest` and a `MutationContext`. It loads the settings, makes one change to a copy, checks the whole copy, and saves it once. Repository calls and folder checks can block.

**Read requests only with `MutationRequest::from_json`.** A request is `{ "expected_revision": 3, "mutation": { "type": ..., ... } }`. Unknown fields, missing fields, wrong types and lists in place of objects are refused, and the error never repeats any of them. Serde alone accepts more, and its errors can repeat a secret. Fields marked `?` are optional, so they can be missing or `null`.

| What | Changes |
| --- | --- |
| Roles | `assign_role { role_id, instance_id? }`. Without an instance, the role uses the host's default |
| Instances | `set_instance_enabled { instance_id, enabled }`, `create_instance { driver_id, display_name, accent_color? }`, `remove_instance { instance_id }` for extra accounts, and `reset_instance { instance_id }` for built-in instances |
| Simple settings | `set_instance_display_name`, `set_instance_accent_color`, `set_instance_program`, `set_instance_config_dir`, `set_instance_extra_args` and `set_instance_credential_inheritance`, all with `{ instance_id, value? }`. Without a value, the setting goes back to its default |
| Models | `set_instance_model_choice { instance_id, value? }`, where `value` is `{ model, effort }`, and `effort` can be `null` but not missing. `add_custom_model { instance_id, model }` and `remove_custom_model { instance_id, model }` |
| Variables | `set_instance_env { instance_id, name, new_name?, secret, value }` and `remove_instance_env { instance_id, name }` |
| Driver fields | `set_instance_driver_field { instance_id, key, value }` and `clear_instance_driver_field { instance_id, key }`. The driver decides whether a field is secret |
| MCP | `upsert_mcp_server { server_id?, display_name, enabled, transport }`, `remove_mcp_server { server_id }` and `set_instance_mcp_enabled { instance_id, server_id, enabled }`. Without a `server_id`, the app adds a server and creates its random ID, which is never used again. With one, that server must exist, and is replaced whole |

For variables and driver fields, `value` is `{ "op": "keep" }` or `{ "op": "set", "value": ... }`. `keep` needs a saved value. It can make a plain value secret, but never the other way. Keeping or renaming a secret preserves its reference. Each replacement gets a fresh ID. In an MCP server's entries, `previous_name?` is for renaming, so that `keep` can find the saved value.

- **MCP servers:** names, programs, arguments and addresses are saved exactly. Entries that a replacement leaves out are removed, with their secrets. Each entry links to the saved one in `previous_name`, or for `keep`, the one with its own name. That entry must exist (`NotFound`), and each can be linked once (`RepeatedPreviousName`). **If an HTTP server's scheme, host or port changes**, compared as parsed URLs so that a default port is the same as none, every secret header needs a new value (`NewOrigin`), so a saved secret is never sent to another server. Header values can't have line breaks, including new secret ones. The new or replaced server must pass the shared attachment rules, including the 1–64 character ASCII name, absolute executable or valid HTTP(S) URL, and argument, variable and header limits described in [Application tools](application-tools.md). Its name must differ from every other saved server's name. New values count towards the 64 KiB budget for all saved servers, including disabled ones. A larger legacy configuration can be repaired one server at a time as long as each edit stays within its previous total. Removing a server also removes it from every instance's `disabled_mcp_servers`, and a host's saved lists that name it aren't changed. Turning one on or off for an instance needs both to exist, even if its agent has no MCP. A failed save writes no secret that it keeps, and never removes an old one.

**The context holds what the host finds out first**, because a change never starts a process or reads the app's environment. `MutationContext::new` takes the home folder and a way to read inherited variables. Add `with_cli_version` for a new account, and `with_model_efforts` for a model choice. **The version must be the driver's default program's**, because that's what the new account uses. The efforts must come from the changed instance's own model list.

- **Revisions:** if the saved revision isn't the expected one, nothing changes, and `Conflict` has the current one. Locked settings always return `Locked`.
- **Each change checks only what it changes.** So saved problems never stop other changes, and can be fixed one at a time. The whole document must still be valid.
- **Names, colors, programs, models and efforts** are saved without the spaces around them. Other text is saved exactly, except for a `~` at the start of a config folder. Blank text is refused in these settings, so use `null` to clear one. A plain variable's value can be blank, but a secret can't be empty, because a launch can't tell it from a missing one.
- **Roles:** an instance that a role uses can't be turned off or removed until each of those roles has another choice. It doesn't matter if the role is assigned it, has it as the default, or follows another role. `InUse` lists the roles. A role can only use an instance that's on, available and able to run app sessions, even when it goes back to its default.
- **Removing an account** keeps its folders and logins, and `kept_folders` says where they are. The first is the one it used. If that isn't its own folder, its own one is listed too if it still exists, because it can have an earlier login. Removing an account also clears saved roles that use it and that the host doesn't have, because nobody can see those. **Resetting a built-in instance** turns it on and clears its settings, but roles still use it.
- **Unavailable instances never change,** but an extra account can still be removed, with the same role check. Otherwise, it would always count towards the limit of 100, and nobody could delete its secrets. A field that the driver doesn't have can't be set or cleared, so a newer release's fields stay. Resetting or removing an available instance still clears them.
- **Models:** a change always replaces the model and its effort together, and keeps nothing from the old choice. **A UI can show them separately, but it must always send both.** When the user changes only the model, the UI decides which effort to send. At least one kind of launch must be able to choose a model. The effort is refused if no launch accepts it, or if the model is known not to support it. If it isn't known which efforts the model supports, any effort that a launch offers can be chosen. Otherwise, agents that don't report efforts could never have one. A model, including a custom one, must be a name that launches can pass: one that starts with `-` or has a control character is refused with `UnsupportedModel`. Removing a custom model doesn't change the current choice.
- **Variables:** adding, renaming or changing one refuses names that a shell can't keep (`final_env::check_name`), for every agent and on every platform. Loads never check this, so a saved one can still be renamed or removed.
- **Config folders:** a `~` at the start is replaced once, and the rest of the text is saved exactly. The folder must exist, and its path must be absolute without `..`. It can't be a link, the home folder or a filesystem root. Links are allowed only earlier in the path. On Unix, another real path to the home folder or `/` is refused too, as explained below.
- **Shared config folders:** no other instance of the same driver can use the same real folder, even one that's off. **A folder can have more than one real path**, which `canonicalize` doesn't change. Examples are a bind mount on Linux, and `/Users` and `/System/Volumes/Data/Users` on macOS. So on Unix, two paths are also the same if their nearest existing parts have the same device and inode, and the rest of each path is the same. Other platforms compare only the real paths. **This has been tested with real folders only on macOS.** A built-in instance without one uses its default: the folder in its inherited variable, or else the driver's default folder. A `~` in that variable counts as the home folder, because some agents expand it. If neither folder is known, it isn't compared. **A login shell's startup files can still set another folder, which isn't known here.** Broken links are followed too, because the folder could come back, such as when a disk is mounted. This also applies to resets, but resetting an instance that has no saved folder doesn't change its folder, so it isn't compared. A reset restores an extra account's own folder, even if it's missing, or the agent's default for a built-in instance. **These checks can become outdated, so check the folder again before each launch.**

**If a save's result is unknown, it's never sent again.** The row is read once more, following the rules for unknown saves [above](#saved-settings). If that doesn't show what happened, the result is `UnknownResult`. Load the settings and let the user decide. After any other error, the change wasn't saved and never will be.

### Decision: versioned secrets

Replacing a credential in place could break the saved settings if the next document commit fails. Each replacement therefore gets 128 random bits in a fresh ID, even when the value is identical. Settings and journal rows carry only references. A reference records its backend and, as `store`, which store of that kind has it: `SecretBackendConfig::store_id`, a fingerprint of the exact Keychain service or plaintext folder text, which never holds that text. **Any other service or folder text is another store**, even one that leads to the same folder. Only a store that `holds` a reference reads or deletes it. `SettingsStore::read_secret` reports `WrongBackend` with the reference's backend when the operator changes stores, or when engines that share the settings use different services or folders. A reference saved before schema version 3 has no `store`, so any store of its kind holds it, as before. **But only a store that had it can finish its cleanup**, as below.

- Implement the secret operations on `SettingsRepository` before accepting secret mutations. `reserve_secret` inserts a pending ID and returns a guard that excludes cleanup across engines. Journal identity is the whole reference: its backend, store and ID. Keep a reference's `store`, including none. A lost insertion result prevents the backend write. The mutation keeps every guard until its commit has returned, so a recovery never deletes a value that the new row names. It also drops them if the write or commit fails, including after a caller timeout. Use ownership that the OS releases on process exit. Never hold a database transaction or settings mutex across a credential call.
- `commit_secrets` checks the expected revision and every new pending ID, consumes the reservations, saves the new document and marks retired references deleting in one transaction. `CommitOutcome::Unknown` triggers a reload. The request is never replayed.
- Share one `SettingsStore` or its clones per settings service. Its worker serializes backend calls and admits up to 32 concurrent reads and writes. Writes require capacity before reserving an ID. Removal-only saves can commit even at capacity and share a queue slot for their retired references. A caller times out after 30 seconds, including queue time. All of one save's secret writes share that limit. The worker retains ownership of a slow call until it actually returns.
- Successful saves schedule deletion of their retired versions. Failed saves schedule cleanup of their own reservations. Call `start_secret_recovery()` once at startup for a sweep and further sweeps after saves, at most once per minute. Recovery can take over pending rows at ten minutes and retry deleting rows. The repository claims rows exclusively at a checked revision, **and only rows in the engine's exact store**: `claim_secret_cleanup` gets the `SecretBackendConfig` and must match `holds`, the kind and `store_id`, or no store. Deleting a missing entry succeeds, so an engine with another folder or service of the same kind would otherwise drop rows and leave their values. Each engine cleans up only its own store's entries, and a retired reference keeps its own store, even when another engine retired it. Cleanup reloads the document before deletion and leaves uncertain, referenced or unavailable entries for retry.
- `SecretStore::delete` returns `SecretDeletion::Removed` if the value or a partly written one was there, and `Absent` if neither was. **A reference without a `store` could be in another folder or service of its kind**, so its row is only dropped after a store removed it. Otherwise the row stays deleting for the engine whose store has it, and each sweep tries again. If no store has it any more, for example because one removed it and stopped before dropping the row, the row stays. After checking every store that the engines use, the host can remove it from its journal.
- Enable the config crate's optional `keychain` feature for macOS Keychain. A host may select the explicitly unencrypted plaintext backend on any supported platform. It stages each value in the configured private folder, syncs and renames it. Journal cleanup removes interrupted staging files too. Use a host-controlled path without symbolic links. Unix requires mode `0700` on the folder and `0600` on files. Windows creates and checks owner-only DACLs and rejects reparse points. Unsupported Keychain builds reject new writes before reservation. Ordinary changes and removals can commit. Retired Keychain references remain journaled until a supported build cleans them up.


### Extra Accounts

`account_decision` takes a profile's `separation_evidence()`, the platform and the installed version, and starts nothing. `DriverRegistry::account_decision` uses a driver's evidence and platform. `AgentInstanceConfig::account_decision` returns `None` for a built-in instance, **because the rule never applies to main accounts.**

| Decision | When |
| --- | --- |
| `Tested` | This exact version passed on this platform |
| `Untested` | It's later than the first version that passed here, and has no known problem. **Show a warning** |
| `Blocked(KnownProblem)` | It has a known problem on any platform, even if it passed. A problem's range includes both ends, or has no end |
| `Blocked(TooOld)` | It's older than the first version that passed here |
| `Blocked(UnreadableVersion)` | It's missing, or it isn't two or more numbers with dots between them. **That includes pre-releases.** This can be temporary, so check the version again before blocking anything |
| `Blocked(NoEvidence)` | Nothing has passed on this platform, or the config folder can't be chosen |

Versions are compared as numbers, and missing ones count as 0. Evidence that can't be read never allows more. A pass counts for nothing, and a known problem covers every version on the side that can't be read. **A block stops everything except `FindProgram` and `CheckVersion`**, so a fixed version can be noticed. Use `AccountDecision::allows` for each action. **Only Claude (from 2.1.337) and Codex (from 0.174.0) have evidence, on macOS arm64**, so only they can have extra accounts, and only there. Later versions are `Untested`. [Results](agent-launch-validation.md#separate-accounts)

A new account is on, and no role uses it. Its ID is its driver's ID, `_` and 16 random hex digits. Its folder is the accounts folder plus that ID.

- **The folder is created just before the save.** Nothing can already be at its path, not even a broken link. If a removed account's folder is still there, its ID can't be used again.
- **On Unix, a missing accounts folder and the new one are created with `0700`.** If the new one's permissions aren't exactly that, it's removed and nothing is saved. The accounts folder can't be a link, and its permissions can't let other users change it, even with a sticky bit. Access control lists aren't checked. **Other platforms don't check permissions**, and new folders get them from the folder above.
- **On Unix, other users can't be able to replace anything in the accounts folder's path**, or the account's saved path could lead to another folder. Only this user or root can own the accounts folder, the folders above it, and any links in its path. Other users, including the group, can't write to a folder above it, unless it has a sticky bit, as `/tmp` does. The same goes for everything that a link leads through. If anything breaks these rules, the result is `UnsafeRoot`. If what's already there isn't safe, a missing accounts folder isn't created. **A umask of `002` can make folders that the group can write to**, so remove that permission from each one in the path. This is checked only when an account is created, so it doesn't cover later changes.
- **Once the folder is created, it's always kept, even if the save fails.** Another engine can choose it for an instance as soon as it exists, so removing it could leave saved settings with a missing folder. So a failed save can leave an empty folder, which is never used for another new account.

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
