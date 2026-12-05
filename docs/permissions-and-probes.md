# Permissions, Trust, Compatibility & CLI Probes

This chapter covers permission postures (`Permissions`), folder-trust steering (`TrustPolicy`), foreground trust (`ForegroundPolicy`), static profile compatibility metadata, profile facts and checks of operator input, program lookup, and runtime CLI probes (`probe` feature).

**Prev:** [Agents & Delivery](agents-and-delivery.md) · **Next:** [RPC & Native Adapters](rpc-and-native-adapters.md)

---

## Permission Defaults (`Permissions`)

**By default, `agent-link` launches profile-based PTY and RPC sessions in unattended ("YOLO") mode.** Restrictions require explicit configuration.

Set `AgentSpec::permissions` (for PTY shell launches) or `RpcLaunchOptions::permissions` (for `AgentProfile::rpc_launch_with_options`):

| Variant | Behavior |
| --- | --- |
| `Permissions::Unattended` *(default)* | Adds the profile's unattended flags/env defaults (allowing tools without prompts where supported, and disabling Codex's sandbox). |
| `Permissions::AgentDefault` | Adds no permission flags or env defaults; the CLI's own user/project configuration applies. |
| `Permissions::Custom { args, env }` | Replaces unattended flags/env with your exact arguments and environment variables (host `EnvPolicy::remove` still wins). |

```rust
use agent_link::agent::{AgentSpec, Permissions, ProfileRegistry, RpcLaunchOptions};

let profile = ProfileRegistry::builtin().get("claude").unwrap();

// PTY: use Claude's own configured permission policy
let mut agent = AgentSpec::new(profile.clone());
agent.permissions = Permissions::AgentDefault;

// RPC: supply explicit custom flags
let launch = profile.rpc_launch_with_options(
    &RpcLaunchOptions::default().with_permissions(Permissions::Custom {
        args: vec!["--permission-mode".into(), "default".into()],
        env: vec![],
    }),
)?;
```

> **Note:** `RpcLaunchOptions` is `#[non_exhaustive]`; build from `RpcLaunchOptions::default()` using its `with_*` methods. To choose a program, model or extra arguments, see [RPC choices](rpc-and-native-adapters.md#choosing-the-program-model-and-extra-arguments). Calling the older `profile.rpc_launch(resume, probe)` uses `Permissions::Unattended`.

### Per-Profile Permission Mapping

| Profile | `Permissions::Unattended` (PTY) | `Permissions::Unattended` (RPC) |
| --- | --- | --- |
| `claude` | `--permission-mode bypassPermissions` (if `accepts_bypass_warning()`) | `--permission-mode bypassPermissions` |
| `codex` | `--dangerously-bypass-approvals-and-sandbox` | `-c approval_policy="never" -c sandbox_mode="danger-full-access"` |
| `pi` | *(none; native tools run without approval)* | *(none)* |
| `opencode` | `OPENCODE_PERMISSION={"*":"allow"}` env default (1.x only: 2.4.2 ignores it) | `OPENCODE_PERMISSION={"*":"allow"}` env default (1.x only: 2.4.2 ignores it, so `agent-link-config` sessions add an `OPENCODE_CONFIG_CONTENT` rule from 2.0) |
| `cursor` | `--force` (explicit denies still apply) | `Error::Unsupported` |
| `antigravity` | `--dangerously-skip-permissions` (raw PTY plan) | `agy acp --dangerously-skip-permissions` |

The Antigravity install probe runs `agy --version` with
[updates turned off](#automatic-updates) and leaves sign-in unknown.
The profile supplies no pre-trust flags or startup steering.
[Antigravity validation](antigravity-validation.md)

For OpenCode, a narrow compatibility workaround (`profiles::opencode::OPENCODE_EXTERNAL_DIRECTORY_WORKAROUND` = `r#"{"external_directory":"allow"}"#`) is available for hosts that want to pre-allow external-directory reads in `task` subagents (which OpenCode 1.18.21–1.18.25 otherwise does not forward over ACP) without granting `{"*":"allow"}`. Pass it via `Permissions::Custom` env or `EnvPolicy::set`.

The [permission validation record](permission-validation.md) gives the measured versions and scope. Cursor support is **work in progress**: authenticated `--force` startup/composer behavior remains unverified, and its signed-out recording is not submission evidence. The authenticated check is follow-up validation before removing that label.

### Environment Precedence in `LaunchPlan` / `RpcLaunch`

1. `env_defaults` apply **only** if your `EnvPolicy` does not already set that key.
2. Explicit `env` (e.g. from `Permissions::Custom`) overrides `EnvPolicy::set`.
3. `EnvPolicy::remove` wins over both.
4. On Unix login-shell launches, shell startup files (`.zshrc`, `.bashrc`, etc.) execute afterward and can override environment variables again. An RPC launch with a [`FinalEnv`](#keeping-the-final-environment-final_env) then applies steps 1-3 again.

### Automatic updates

Update settings aren't permissions, so these apply whatever `Permissions` you choose:

| Profile | Setting | Evidence |
| --- | --- | --- |
| `antigravity` | `AGY_CLI_DISABLE_AUTO_UPDATE=true` as an environment default, for terminal launches, RPC launches and probes | Google's troubleshooting page documents it, and the 1.5.20 program contains the name. **No test has shown that it stops an update.** |
| `codex` | `-c check_for_update_on_startup=false` for terminal launches | It hides the update prompt (0.154.0). The rest comes from the 0.172.0 source, not a live test. |

Launches and probes don't change update settings for the other profiles.

- **Antigravity:** to turn updates back on, set the variable yourself in `EnvPolicy` or in
  `Permissions::Custom`'s `env`. Removing it in `EnvPolicy` keeps it unset. Operators can't
  set it, because `check_user_env` refuses it. On Unix, startup files can still change it,
  unless an RPC launch has a [`FinalEnv`](#keeping-the-final-environment-final_env) or the
  check uses [`probe_profile_detailed`](#checking-one-instance-probe_profile_detailed).
  `AgentProfile::no_update_env` lists the variables that probes set. **A host profile that
  overrides it must also add them to its launches' `env_defaults`.**
- **Codex background server:** in 0.172.0, an interactive launch can start or reuse a shared
  server that updates itself. Most `-c` settings rule that out, including this one, so the
  profile's terminal launches don't use that server. Adding `--no-daemon` isn't needed.
  RPC launches use `codex app-server` over stdio, which doesn't run the startup check or
  start the updater. **A server that another Codex launch started still updates itself.**
  Only the user's own `updater.autoUpdateEnabled` setting, in
  `app-server-daemon/settings.json` under `CODEX_HOME`, controls that. This library never
  changes it.

---

## Trust Policy & Foreground Policy

### Folder Trust (`TrustPolicy`)

Folder trust is separate from `Permissions` and defaults to **off** (`TrustPolicy::default()` = `PreTrust::Off, steer_dialogs: false`), leaving workspace trust dialogs for the user.

Call `TrustPolicy::unattended()` (`PreTrust::FlagsOnly, steer_dialogs: true`) for automated/headless flows. Be aware of persistence side effects:
- **Cursor** `--trust` saves `~/.cursor/projects/<cwd-slug>/.workspace-trusted`.
- **Claude** accepting the bypass warning saves `"skipDangerousModePermissionPrompt": true` in `~/.claude/settings.json` (and answering its trust dialog saves trust in `~/.claude.json`).
- **Pi** answering its default `PiTrust::Persist` dialog saves `~/.pi/agent/trust.json`; use `PiProfile::with_trust(PiTrust::SessionOnly)` or `--approve` (`PreTrust::FlagsOnly`) to avoid writing `trust.json`.
- **Codex** `-c projects=...` pre-trust flag writes nothing to disk (not used under `cmd.exe`).

`steer_dialogs` covers every startup dialog. To leave only the trust dialog to the user, use
`AgentProfile::leaving_trust_to_user()` with steering on and `PreTrust::Off`. Of the
built-ins, only Claude supports this.
[Rules and limits](agents-and-delivery.md#leaving-a-startup-dialog-to-the-user)

### Foreground Trust (`ForegroundPolicy`)

`AgentSpec::foreground_policy` governs strict delivery (`SendOptions::strict`) and relaunch checks:
- `ForegroundPolicy::ExactOnly` *(default)*: accepts only `Confidence::Exact` (Unix `tcgetpgrp`). Refuses automatic launch/strict delivery on Windows.
- `ForegroundPolicy::AcceptHeuristic`: accepts `Confidence::Heuristic` (Windows Toolhelp process snapshot).

---

## Profile Compatibility Metadata (`compatibility`)

Without spawning anything, `profile.compatibility()` returns `agent::compatibility::Compatibility`:
- `revision: Option<&'static str>` — crate version (not CLI version).
- `pty: Support`, `rpc_launch: Support`, `login_check: Support` (`Supported`, `Unsupported`, `Unknown`).
- `evidence: &'static [Evidence]` — operation-scoped provenance records naming `operation`, `kind` (`Declaration`, `Negotiated`, `SyntheticFixture`, `CapturedTerminal`, `CapturedTranscript`, `LiveCheck`), optional `cli_version` / `platform`, and `source`.

Claude has separate `CapturedTranscript` records for binding the writer and parsing final replies. Both cover direct PTY launches of Claude Code 2.1.296 on macOS arm64. The host must control the configuration directory and enforce one writer per observed session. The capture shows a second CLI resuming an active UUID and appending indistinguishable turns. [Paired recordings](../tests/fixtures/transcripts/claude-2.1.296/README.md)

---

## Profile facts

`AgentProfile` describes each CLI for a host's settings. These methods start nothing, and
all have defaults, so existing host profiles still build: the display name is the ID, and
the other facts are empty.

| Method | What it returns |
| --- | --- |
| `display_name()`, `homepage()` | The agent's name and home page |
| `config_dir_env()` | The variable that moves its config folder |
| `default_config_dir()` | The folder it uses without that variable, as a path in the home folder with `/` between its parts. `None` means that it isn't known |
| `shared_login_dirs()` | Paths in the home folder, with `/` between their parts, that it reads whatever its config folder is, and that can sign it in. Only Claude has one: `.config/anthropic` (`AppData/Roaming/Anthropic` on Windows), its Anthropic profiles. **A host must not run other config folders while one exists.** agent-link-config looks in the inherited home, and sets that home for the account's processes, so a login shell's startup files can't move it. If that home isn't absolute, it blocks the account, because the agent would read it from another folder. **On Windows, Claude uses `%APPDATA%\Anthropic`, which can be moved away from the home. This isn't handled yet: check it before adding Windows evidence** |
| `default_model_alias()` | The entry in its own model list that only means its default model, which is the same as choosing none. Only Claude has one, `default`. **This comes from another app's source. It hasn't been tested live, and the recorded lookup doesn't include it** |
| `excluded_model_env(inherit_credentials, choice)` | Inherited model defaults to clear for this instance and explicit launch choice. Probes pass no choice. |
| `managed_launch_env()` | Inherited variables that can override a session or terminal's managed access or launch options |
| `api_key_env()` | Variables that hold a credential, or name a file that holds one |
| `routing_env()` | Variables that choose where requests go, or as whom, including where a cloud account's credentials are found |
| `login_storage_env()` | Other variables that move where logins, or state that may hold one, are kept |
| `model_list_env()` | Other variables that can change which models it lists, such as ones that name a config file or hold config. Launches and model lookups keep them, so a host that caches a model list should key it by their values too. OpenCode lists `OPENCODE_CONFIG`, `OPENCODE_CONFIG_CONTENT`, `OPENCODE_CLI_CONFIG_CONTENT`, `XDG_CONFIG_HOME` and `OPENCODE_TEST_HOME`. Antigravity lists its `AGY_LLM_GATEWAY_MODELS` and `AGY_LLM_GATEWAY_TIER_*` variables and `ANTIGRAVITY_APP_DATA_DIR`, by their names only |
| `sign_in_command()` | `SignInCommand`. Use `direct_args(program, provider)` for a resolved direct PTY. Only Pi needs a provider |
| `separation_evidence()` | Tests of whether two config folders keep separate logins |
| `efforts()` | The [efforts](agents-and-delivery.md#pty-model-and-reasoning-effort) that its launches accept. Empty by default, which doesn't mean that all are refused |

**No separation evidence means unproven.** Only Claude 2.1.337 and Codex 0.174.0 have
passed, on macOS arm64 ([results](agent-launch-validation.md#separate-accounts)). A record is either
a pass (CLI version, operating system, architecture and date) or a known problem. A
problem's version range includes both ends and may have no known end. The host compares
the versions.

| Profile | Config folder | Default folder | Sign-in command |
| --- | --- | --- | --- |
| `claude` | `CLAUDE_CONFIG_DIR` | `.claude` | `claude auth login` |
| `codex` | `CODEX_HOME` | `.codex` | `codex login` |
| `opencode` | `OPENCODE_CONFIG_DIR` | not known | `opencode auth login` |
| `pi` | `PI_CODING_AGENT_DIR` | `.pi/agent` | `pi auth login <provider>` |
| `cursor` | `CURSOR_CONFIG_DIR` | not known | `agent login` (or `cursor-agent login`) |
| `antigravity` | none | not known | `agy acp --login` |

### Sources and gaps

The lists were checked on November 29, 2026. "Program" means that the name was found in the
installed macOS arm64 program, **which doesn't show what it does**. No list was tested by
signing in. The AWS SDK's standard variables are in the Claude, Codex, OpenCode and Pi
lists. Claude's and Pi's docs cover some of them, and the rest are AWS SDK names. Claude's
Azure and Google names, and OpenCode's and Pi's OpenAI, Anthropic and Google names, also
include ones from the SDKs bundled with them. A cloud account's folders, such as
`AWS_LOGIN_CACHE_DIRECTORY`, `AZURE_CONFIG_DIR` and `CLOUDSDK_CONFIG`, are routing
variables. They choose a cloud account and don't move the agent's own login.

| Profile | Sources | Known gaps |
| --- | --- | --- |
| Claude 2.1.332; names rechecked in the 2.1.336 program | [Variables](https://code.claude.com/docs/en/env-vars), [sign-in order](https://code.claude.com/docs/en/authentication), [Bedrock](https://code.claude.com/docs/en/amazon-bedrock), [Vertex](https://code.claude.com/docs/en/google-vertex-ai), [Foundry](https://code.claude.com/docs/en/microsoft-foundry), [AWS](https://code.claude.com/docs/en/claude-platform-on-aws), [federation and profiles](https://platform.claude.com/docs/en/manage-claude/wif-reference), `--help`. Program only: `CLAUDE_SECURESTORAGE_CONFIG_DIR`, `XDG_CONFIG_HOME`, `CLAUDE_CODE_FEDERATION_CACHE_DIR`, `CLAUDE_CODE_FORCE_WINDOWS_CREDMAN`, `AZURE_*`, `AZD_CONFIG_DIR`, the bridge, artifact, memory and messaging tokens and URLs, `CLAUDE_CODE_MARL_SORREL`, every variable here that isn't on those pages, and hidden options such as `--pool` | **An Anthropic profile in the default folder (`~/.config/anthropic`, or `%APPDATA%\Anthropic`) can sign in every `CLAUDE_CONFIG_DIR`. Removing variables doesn't stop that,** so `shared_login_dirs()` names it, and agent-link-config blocks extra accounts while it exists. On macOS, the Keychain item's name ends with a hash of `CLAUDE_CONFIG_DIR` only when that variable is set, and `CLAUDE_SECURESTORAGE_CONFIG_DIR` (even empty) replaces it. `USER` names the Keychain account and `HOME` moves the default profile folder. There are many undocumented variables, so more may matter. `VERTEX_REGION_*` names depend on the model and only choose a region, so they aren't listed |
| Codex 0.172.0 | [Variables](https://learn.chatgpt.com/docs/config-file/environment-variables), [config keys](https://learn.chatgpt.com/docs/config-file/config-reference), [sign-in](https://learn.chatgpt.com/docs/auth), `--help`. Program only: every variable here that isn't on those pages, such as `OPENAI_BASE_URL`, `CODEX_OSS_*` and `CODEX_EXEC_SERVER_URL`, plus `--not-so-yolo`, some subcommands and some config keys | A custom provider's `env_key` can name any variable. `CODEX_SQLITE_HOME` isn't known to hold a login. It's listed so that accounts don't share state. Logins can be in the system keyring, and whether they are separate there is untested |
| OpenCode 2.4.2 | [Providers](https://opencode.ai/docs/providers/), [CLI](https://opencode.ai/docs/cli/), [models.dev](https://models.dev/api.json), `--help`. Program only: `OPENCODE_CONFIG_DIR`, `OPENCODE_CONFIG`, `OPENCODE_CONFIG_CONTENT`, `OPENCODE_CLI_CONFIG_CONTENT`, `OPENCODE_PASSWORD`, `OPENCODE_MODELS_*`, `XDG_*`. From 1.x: `OPENCODE_AUTH_CONTENT`, `OPENCODE_PERMISSION` | **The key list is incomplete.** Providers can use any variable that models.dev names, and it named 321. The shared background service can also have its own environment |
| Pi 1.7.0 | The package's `docs/providers.md`, `docs/llama-cpp.md`, `docs/environment-variables.md` and `docs/cli.md`, and `dist/cli/*.js`. Names that aren't in those docs come from the rest of `dist/` | Custom providers and extensions can use other variables. `HF_HOME` and `XDG_CACHE_HOME` can also change where a Hugging Face token is found, but they aren't listed because they move much more than that |
| Cursor (not installed) | [Sign-in](https://cursor.com/docs/cli/reference/authentication), [options](https://cursor.com/docs/cli/reference/parameters), [configuration](https://cursor.com/docs/cli/reference/configuration). `CURSOR_DATA_DIR` comes from the existing transcript evidence | Only documented options are covered, and the docs name no routing variable. Whether `CURSOR_DATA_DIR` holds logins isn't known |
| Antigravity 1.5.20 | [Sign-in](https://antigravity.google/docs/install), [reference](https://antigravity.google/docs/cli/reference), `agy --help`, `agy acp --help`, [1.5.17 check](antigravity-validation.md). The sign-in page says the CLI ignores `GOOGLE_API_KEY`, but the program mentions it, so it's listed. The page names `GOOGLE_GENAI_USE_VERTEXAI` for the SDK, and it's also in the program. Program only: `GOOGLE_GENAI_USE_ENTERPRISE`, `CLOUD_CODE_URL`, `GOOGLE_APPLICATION_CREDENTIALS`, `AGY_LLM_GATEWAY_*`, `AGY_ACP_ENABLE_GATEWAY_AUTH`, `AGY_CDE_*`, `JETSKI_*`, `AGY_CLI_FORCE_FILE_TOKEN_STORAGE` | Logins are in the system keyring. `AGY_CLI_FORCE_FILE_TOKEN_STORAGE` seems to use a file instead, but that's untested. `ANTIGRAVITY_APP_DATA_DIR` is in the program, but it isn't known whether Antigravity reads it. It isn't listed as a config folder, and the environment check refuses it |

### Checking operator input

Use these checks on settings that an operator adds. Don't pass the profile's own arguments:
the checks would refuse those too. `RpcLaunch::for_profile`, `claude::launch_with_options`
and `DirectLaunchBuilder` run `check_user_args` on extra arguments. No launch runs
`check_user_env`, so the host must.

- **`check_user_args(args)`** refuses options that change access or routing, and ones that
  replace something the host manages. That includes the model, effort, session, MCP
  servers, config folder, working folder and transport. Subcommands that replace the
  session are refused. So is a listed option at the end that's missing its value.
- **`check_user_env(name)`** needs only the variable's name, so secrets don't have to be
  read. It refuses variables that change access, the config folder, the home and Windows
  app data folders, and other managed settings. **`CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` is
  refused because it makes Claude use its default permission mode, whatever the launch
  asks for.** For Claude, the refused variables also include
  `ANTHROPIC_DEFAULT_*_MODEL`, which changes what `--model opus` runs. With a cloud
  provider, choose its full model ID instead. **Routing variables are accepted here**, but
  the same choice as an argument is refused. Key and login storage variables are accepted
  too. A host that keeps accounts apart must refuse login storage itself. **This checks
  only what an operator adds.** A refused variable, such as
  `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB`, can still be inherited or set by shell startup
  files, so a host that needs full access must check the final environment too.

Both return `Error::InvalidInput`, which names the option, subcommand, config key or
variable **but never repeats a value**. `--autocompact`, `CLAUDE_CODE_AUTO_COMPACT_WINDOW`,
`CURSOR_API_KEY` and `GEMINI_API_KEY` are accepted. A host with its own field for one of
these should refuse it elsewhere.

**These checks find conflicts. They aren't a sandbox.** Unknown options are accepted,
except Codex config keys and features, and later CLI versions can add new ones. The scanner treats a word as another option's value
only if the CLI does the same, or stops with an error. `--` never ends the checks, because
an option that isn't listed could take it as a value. In a group of short options, only
the first letter can take the next word. In Claude's `-dn`, for example, `n` may be the
value of `-d`. This can refuse harmless text, such as `-dapi` (use `--debug=api`):

| Profile | How arguments are read |
| --- | --- |
| Claude, Codex | A needed value can start with `-`. Claude takes it, and Codex's parser should stop with an error. Short options can be joined, as in `-mvalue`. **Claude 2.1.332 finds `--bare` and `--safe-mode` in every word before `--`, even in place of a value. It finds `--ignore-persisted-trust`, `--session-tunnel`, `--handle-uri`, and `--tmux` with `--worktree`, in every word.** Its other early lookups, such as `--settings`, skip the values of options they know. The check refuses all of these flags there in case that changes, so it can refuse a harmless value |
| OpenCode | **In 2.4.2, a word that starts with `-` is always an option, apart from numbers. Short names also work after two dashes, so `--s` is `--session`.** `--prompt --auto` turns on auto-approve, so it's refused. A bare word is the project folder, so it's refused too |
| Cursor | Cursor's parser hasn't been checked, so no word is skipped as an option's value |
| Pi | Short options are never joined. **`--agent-dir` is read first, even in place of a value.** `--no-extensions` is refused because it also turns off the built-in MCP support. Pi keeps `--name=value` for extensions, but those names are refused there too |
| Antigravity | Go's `flag` package: `-model` and `--model` are the same, and `--switch=false` turns a switch off |

**Codex's `-c` accepts only keys known to be safe**, such as `tui`, `history` and
`shell_environment_policy`. There are too many others to check one by one, some have old
names, and they change between versions. `--enable` and `--disable` are checked as
`features.<name>`, and only a short list of features is accepted. Errors name the main
refused keys, including all `agents` keys, because a role's config file can set anything.
Refusing a key also refuses the keys below it and the tables above it. For example,
`-c features={…}` could set `features.network_proxy`.

---

## Finding a Program (`program`)

`program::find_program` (feature `agent`) finds an agent's program and the `PATH` its
process should get, so that a check and a launch can use the same ones. **It only looks
them up.** To use the result for an RPC launch, pass it on as a
[final environment](#keeping-the-final-environment-final_env).
[`probe_profile_detailed`](#checking-one-instance-probe_profile_detailed) takes it too. The
other probes don't use it.

```rust
use agent_link::agent::ProfileRegistry;
use agent_link::env::EnvPolicy;
use agent_link::program::{ProgramError, ProgramOptions, find_program};

let profile = ProfileRegistry::builtin().get("claude").unwrap();
let mut options = ProgramOptions::default(); // 8 s, the user's login shell
options.cwd = Some("/path/to/project".into());

match find_program(profile.launchers(), &EnvPolicy::default(), &options) {
    Ok(found) => println!("{}", found.program.display()), // found.path: the final PATH
    Err(ProgramError::NotFound) => println!("not installed"),
    Err(error) => println!("could not check: {error}"),
}
```

- **Input:** each program is an executable name or an absolute path, without arguments.
  Pass the launchers in order, or only the operator's own program if there is one. The
  caller's order beats the order of `PATH`. Use the launch's own shell, working folder and
  complete `EnvPolicy`, including the launch's environment (`merge_env_into`). Anything
  invalid is refused before the shell starts.
- **Result:** `ResolvedProgram` has the absolute path and the final `PATH`. An absolute
  program gets that `PATH` too, for the programs it starts. `Debug` hides `PATH`. On Unix,
  unlike `EnvPolicy::effective_path`, it leaves out an empty last prefix, which would mean
  the working folder.
- **`PATH` on Unix:** startup files run in the same login shell as an RPC launch. A `PATH`
  that the caller set (`EnvPolicy::configured_path`) then replaces theirs. An inherited or
  removed one doesn't count, so theirs is used. `path_prepend` goes in front. A folder can
  appear twice if the shell already had it, which doesn't change the result. **If the caller
  set no `PATH` and the login shell exports none, the lookup fails with `NoPath`.**
  `/bin/sh` would make one up, and that can include the working folder. This can happen
  with `/bin/sh` as the login shell and `inherit: false` or a removed `PATH`. If
  `/bin/sh` automatically exports its default, as some BusyBox builds do, the lookup
  verifies that the name was present before the script started. This check needs Linux
  procfs and a system `grep` with NUL-delimited input. When it cannot confirm the name,
  the lookup returns `NoPath`.
- **What can be found:** only files that this user can execute. Aliases, shell functions,
  and empty or relative `PATH` entries are never used, but those entries stay in the
  returned `PATH`. **`~` isn't expanded.** With `export PATH="~/bin:$PATH"`, Bash can run
  a program in `~/bin`, but Zsh can't. The lookup never uses that folder. If the program is
  also in a folder it can search, that one is used, even if it comes later. If it's only in
  a `~` entry, the error is `TildeInPath`. This uses `HOME` from the policy, and doesn't
  check entries for other users, such as `~other/bin`. Use `$HOME/bin` instead.
- **Windows:** there is no login shell. The search uses `PATHEXT` on
  `EnvPolicy::effective_path`, as before, but skips relative entries. The `PATHEXT` is the
  one the policy gives the child (`EnvPolicy::child_var`), or Windows' default if it gets
  none, not the host's. RPC launches use the same one. This hasn't been run on Windows.

**Only `ProgramError::NotFound` means that the program is missing.** The other errors mean
that the lookup couldn't tell, or that the program can't be used as `PATH` is now:

| Error | Cause |
| --- | --- |
| `InvalidInput` | An invalid program, shell or working folder. Nothing was started |
| `Io` | The shell couldn't start, or its output couldn't be read |
| `TimedOut` | The shell, or the lookup it ran, took too long |
| `ShellFailed` | The shell, or the lookup it ran, failed |
| `OutputTooLarge` | More than 64 KiB of normal or error output. The result holds `PATH` twice, so a `PATH` of about 32 KiB or more also causes this |
| `TildeInPath` | The program is only in a `PATH` entry that starts with `~`. Bash may still be able to run it |
| `NoPath` | The caller set no `PATH`, and the lookup could not confirm one from the login shell |
| `NoResult` | The shell finished without running the lookup |
| `InvalidResult` | A damaged result, or one that doesn't match the caller's `PATH` settings or a second search |

**How the result is checked.** The login shell uses `exec` to run one fixed `/bin/sh`
script, which prints the result between random markers. All other output is ignored, and
none is ever returned, logged or included in an error. `PATH` values go through temporary
environment variables, which the script removes, and never through arguments. The program
names go through variables too, so the login shell's line holds only ASCII text, and no
[locale](#keeping-the-final-environment-final_env) can make it run part of a name. Inherited
shell functions and options, such as a function called `test` or `SHELLOPTS=xtrace`, can
make a lookup fail, but not change the answer. `SHELLOPTS` is never passed to `/bin/sh`, or
to the login shell unless the caller sets it. **If it includes `history`, the next Bash can
cut the user's history file down as it starts.** The script turns off `xtrace` and
`allexport`, and removes functions that could replace its commands. Rust then searches the returned `PATH` again and must find the same
thing, including when nothing is found. That `PATH` must also include the caller's `PATH`
and prefixes. If the caller set neither, Rust has nothing to compare it with. **This isn't
protection against a hostile login shell or startup file**, which can already change what
a launch runs.

**Limits:**

- **This finds a file, not a version.** A version manager's shim, such as one from asdf or
  mise, is returned as it is, and can still choose a version each time it runs. Check the
  CLI's own version too. Symlinks aren't followed, and the file can change afterwards.
- A lookup runs the startup files, so their side effects happen again. It blocks for up to
  the timeout (one day at most), plus up to two seconds to clean up. Starting the shell and
  the second search can't be interrupted, so it can take longer if either is slow.
- After the shell exits or times out, its process group is killed, even after a successful
  lookup. **A process that moved to another group or session isn't, even after a timeout.**
  For example, `set -m` in a Bash startup file gives each background job its own group.
- A process left by a startup file doesn't block the result. If the shell's output stays
  open when it exits, the lookup waits up to 0.2 seconds before it kills the group, because
  a process can still be passing on the output, such as `tee` after `exec > >(tee log)`.
  **If it needs longer than that, the result can be lost, and the lookup fails.** If the
  output is still open after that, the lookup waits up to another half a second. Neither
  wait goes past the timeout, and the output read by then is kept. The lookup then closes
  the output. If a process outside the group writes to it after that, it gets `SIGPIPE`,
  or an error if it ignores that signal.
- `/bin/sh` must have `test` and `printf` built in. Otherwise `PATH` values could appear in
  process arguments, or the lookup could fail. Every shell below has both.
- Tested with Bash 3.2 and Zsh 5.9 as login shells on macOS. Fish isn't installed there, so
  its tests were skipped. The script alone was also tested with dash, ksh and Zsh's `sh`
  mode. BusyBox isn't installed there, and nothing has been run on Linux.

---

## Keeping the Final Environment (`final_env`)

On Unix, RPC launches run startup files **after** the launch's environment is set. They can
bring back a key that the launch removed, or change its config folder, its `PATH` or a
profile default such as `OPENCODE_PERMISSION`. A `FinalEnv` (feature `agent`) sets all of
it again after they run. **It's optional, and launches without one haven't changed.**

```rust
use agent_link::final_env::FinalEnv;
use agent_link::program::find_program;
use agent_link::rpc::{RpcChild, RpcSpawn};

// Look up the program with the launch's complete environment, shell and folder.
let mut env = spec.env.clone();
spec.launch.merge_env_into(&mut env);
let found = find_program(profile.launchers(), &env, &options)?;
spec.launch.launcher = found.program.to_str().unwrap().into();

let final_env = FinalEnv::new(found.path)
    .without_inherited(profile.api_key_env())
    .without_inherited(profile.login_storage_env());
let spawn = RpcSpawn::from(spec).with_final_env(final_env);
spawn.preflight()?;
let (child, events) = RpcChild::spawn(spawn)?;
```

`RpcChild`, `ClaudeSession`, `CodexAppServer` and `AcpClient` all accept an `RpcSpawn` or a
plain `RpcSpawnSpec`. To check an `RpcSpawn` before replacing a running child, use
`RpcSpawn::preflight`. The final values are worked out when the process starts, after all
merges and adapter changes, such as Claude's resume argument:

- **Values:** every variable in the launch's complete `EnvPolicy`, including profile
  defaults, launch and tool values. If a name is set twice, the last value is used. Values
  stay exactly the same, with any quotes, newlines, shell syntax or bytes that aren't UTF-8.
- **Removals:** `EnvPolicy::remove` still wins over a value. `without_inherited` is for
  inherited names, and **a value that the launch sets wins over it**. Startup files don't
  get these inherited values either.
- **`PATH`:** exactly the one in `FinalEnv::new`. `find_program` has already added
  `path_prepend`, so it isn't added again. This `PATH` is used even if the policy removes
  `PATH`.
- **Program:** it must be an absolute path, such as the one from `find_program`. A shell
  would search for a name again, perhaps in the working folder, and Zsh could run one of its
  own commands instead.
- **Everything else:** other variables from startup files stay, apart from the limits below.

**Names are checked before anything starts.** A problem returns `Error::EnvName` with the
name. It never includes a value.

| `EnvNameError` | Cause |
| --- | --- |
| `Invalid` | With a login shell, a name that isn't only ASCII letters, digits and `_`, or that starts with a digit. Otherwise, a name that is empty or contains `=` or NUL |
| `Duplicate` | A `FinalEnv` lists a name twice, or lists `PATH` |
| `CannotSet` | With a login shell, setting a name that a shell manages, such as `UID`, `PPID`, `RANDOM`, `SECONDS`, `LINENO`, `OPTIND`, `SHLVL` or `IFS` |
| `CannotRemove` | With a login shell, removing a name that is read-only in a shell, can't be unset, or is set again. `SHELLOPTS` can be removed, because `/bin/sh` never gets it |

The last two lists cover every shell that could be `/bin/sh`, not only this computer's. A
few names are there because setting them does something else. When Bash sets
`HISTFILESIZE`, it immediately cuts the user's history file down to that size. Some `IFS`
values make Bash 3.2 split the program's arguments, and no shell uses an inherited `IFS`.
Zsh can print the values of `REPORTMEMORY` and `REPORTTIME`. Names that only Zsh or ksh
manages, such as `GID` and `USERNAME`, are refused on every platform too. Before
saving a name, check it with `final_env::check_name`. It gives the same answer on every
platform.

**How it works.** The login shell uses `exec` to run one fixed `/bin/sh` script through
`env`, and the script uses `exec` to start the program. The process ID, group, session,
cleanup and arguments don't change. Values go through temporary environment variables with
random names. **They are never in arguments, which other processes can see. The script
never prints them, and an inherited `SHELLOPTS=xtrace` can't show them.** The script
removes the temporary variables. **The program's path and its arguments go through
temporary variables too**, so the login shell's line holds only fixed text and names, all
ASCII. The script reads them in the `C` locale, and doesn't start the program if one is
gone. Until the program starts, the process list shows neither its path nor its arguments. Exported functions can't change the result. If a startup
file loses a value, or the shell changes one, the program doesn't start, and the error
names the variable. Each value added about 0.7 ms on an Apple silicon Mac. **This isn't
protection against a hostile login shell or startup file.** On Windows, or without a login
shell, the same final values are set directly.

**With a `FinalEnv` and a login shell, `SHELLOPTS` is never passed on.** An inherited one
is removed before the login shell starts, because with `xtrace`, Bash would print any value
that a startup file uses. One that a startup file exports is removed before `/bin/sh`
starts. Otherwise, if it includes `history`, the next Bash can cut the user's `HISTFILE`
down to 500 lines as it starts. An interactive Bash login shell always adds `history` to
it. The launch's policy can't set `SHELLOPTS`, but it can remove it, so a launch and its
lookup can use the same policy. `find_program` does the same, unless the caller sets
`SHELLOPTS`. `probe_profile_detailed` uses this step. With a login shell, the grouped
probes remove an inherited one too, unless the policy sets it, but not one that a startup
file exports. **RPC launches without a `FinalEnv` still pass `SHELLOPTS` on, as before.**

**Limits:**

- **`/bin/sh` can replace, add or drop variables that it manages**, unless they're
  configured. For example:
  - Most shells change `PWD`, `OLDPWD`, `SHLVL`, `_` or `IFS`.
  - Bash drops `PS1`, `PS2` and `COMP_WORDBREAKS`, and replaces names such as `BASH`,
    `BASH_VERSION` and `OPTERR`. It sets an exported `BASH_EXECUTION_STRING` to the script,
    which has no values in it, and an exported `POSIXLY_CORRECT` to `y`.
  - Zsh changes names such as `OSTYPE`, `MACHTYPE`, `TTY` and `LOGNAME`. ksh sets `A__z`.
  - dash and Zsh drop names that aren't only letters, digits and `_`.
- **Exported functions:** if Bash is `/bin/sh`, it drops any that it can't read, and prints
  an error with part of the function. This happens when the login shell's Bash is newer.
  For example, Bash 3.2 can't read a function that uses `;;&`. It happens as Bash starts,
  so the script can't prevent it.
- **On macOS, `DYLD_` variables from startup files are lost,** because `env` and `/bin/sh`
  are protected. Inherited ones are lost too, even with a login shell that isn't protected
  and would otherwise keep them, such as Homebrew's Bash. **To give a program one, set it in
  the launch's `EnvPolicy`.** Configured ones reach the program. Without this step, Apple's
  own login shells lose them.
- **Each argument adds about 150 bytes to the login shell's line**, for its variable's
  name. Linux limits one argument of a process to 128 KiB, so a launch with more than about
  800 arguments can't start there.
- **Launches without this step still have their arguments in the login shell's line, and so
  does a launch line typed into a terminal's shell.** With Bash or ksh, and a locale such as
  Shift-JIS, Big5, GBK, GB2312 or EUC, the last byte of some UTF-8 characters and the
  closing quote after it are read as one character. The launch can then fail or use the
  wrong arguments, or **the shell can run text from an argument as code**. No quoting
  prevents it, and a startup file can set the locale, so it can't be checked first. Zsh and
  dash read their lines byte by byte and don't do this. On macOS, Bash 3.2, Bash 5.3 and
  ksh 93u+ all did, and GB18030 and Big5-HKSCS were the only such locales that didn't.
  **With this step, and in `find_program` and `probe_profile_detailed`, the line holds only
  ASCII text, so it can't happen.** Fish wasn't tested.
- Bash 5 doesn't start at all if `POSIXLY_CORRECT` is exported with a function named after
  a special builtin, such as `exec`. The program then doesn't start.
- A function named `exec` in a Bash login shell can stop the launch. It can't start the
  program with other values.
- Zsh and ksh treat some names as numbers, such as `COLUMNS` and `TMOUT`. ksh also refuses
  a locale that it can't use. If one of them is `/bin/sh` and would change a value, the
  program doesn't start.
- **Startup files can still print values themselves,** with or without this step. One that
  turns `xtrace` on prints any value that it uses, or that its own `PS4` asks for. A shell
  can also print a configured locale that it can't use as it starts. All of this comes
  before the script, and an RPC exit event includes the end of stderr.
- `RpcSpawnSpec::trace` logs the start of the command. With this step, that's mostly the
  script, so the program's own arguments may be cut off. It never logs environment values.
- Startup files can read the temporary variables, as they can read the launch's own values.
  Each value takes up space twice, which counts towards the system's limit.
- Tested with Bash 3.2, Bash 5.3 and Zsh 5.9 as login shells on macOS, where `/bin/sh` is
  Bash 3.2. The script alone was also tested with Bash 5.3, dash, ksh and Zsh's `sh` mode.
  Fish and BusyBox aren't installed there, so their tests were skipped. Nothing has been run
  on Linux or Windows.

---

## CLI Installation & Sign-In Probes (`probe` feature)

Enable the `probe` feature (implies `agent`) to inspect whether agent CLIs are installed and signed in. Probes block up to their timeout and run one thread per profile — call them on a worker thread, never on a UI thread.

### Quick Summary (`probe_agents`) vs Detailed Reports (`probe_agents_detailed`)

Runnable example: [`examples/probe_agents.rs`](../examples/probe_agents.rs) (`cargo run -p agent-link --example probe_agents --features probe`).

```rust
use agent_link::agent::{profiles, Timing};
use agent_link::env::EnvPolicy;
use agent_link::probe::{probe_agents_detailed, ProbeMode, ProbeOptions};

let mut env = EnvPolicy::default();
env.remove("SECRET_TOKEN");

let mut options = ProbeOptions::default();
options.timeout = Timing::default().probe_timeout; // default 8s
options.mode = ProbeMode::LoginShell;              // or ProbeMode::Direct

let reports = probe_agents_detailed(&profiles::builtin(), &env, &options);
for (id, report) in &reports {
    println!(
        "{id}: installed={} signed_in={:?} readiness={:?}",
        report.result.installed, report.result.signed_in, report.readiness
    );
}
```

### Three-Way Sign-In Semantics (`ProbeResult`)

`ProbeResult { installed: bool, signed_in: Option<bool> }`:
- `installed`: `true` if a configured launcher answered `--version` with exit code `0`. A legacy `false` is inconclusive when the probe could not run. If the host working directory cannot be read, detailed reports retain `RuntimeReadiness::Untested` and `ContextDiagnostic::WorkingDirectoryUnavailable`; no commands run. Supply an explicit absolute `ProbeOptions::cwd` to avoid depending on that directory.
- `signed_in`:
  - `Some(true)`: the profile's `login_check` command exited `0`.
  - `Some(false)`: the login check exited non-zero **and** its output matched `signed_out_marker`.
  - `None`: unknown ("assume fine" — e.g. no `login_check`, not installed, timed out, truncated/non-UTF-8 output, or unrecognized message). Never treat `None` as signed out.

### Context Modes, Bounds, and Caveats

- **`ProbeMode::LoginShell` (default):** on Unix runs through `<shell> -l -i -c` (or `<shell> -c` for `sh`); startup files may alter `PATH`, `cwd`, or env (`ContextDiagnostic::ShellMayOverrideContext`), and aliases/functions have no resolved executable path. The shell never gets an inherited `SHELLOPTS`, unless the policy sets it: with `xtrace`, Bash would print what its startup files run, values included, into `version_output`. A startup file can still export one. On Windows, resolves directly on `PATH`/`PATHEXT`.
- **`ProbeMode::Direct`:** resolves launchers directly using `env.effective_path()` in `cwd` and populates `ProbeObservation::executable` (reused for the login check). An inherited `SHELLOPTS` is passed on.
- **`EnvPolicy`:** the full policy (`inherit: false`, `set`, `remove`, `path_prepend`) is applied to both `--version` and login-check commands.
- **Bounds:** each stream retains at most **8 KiB** while draining excess output.
  Truncated or invalid UTF-8 login output forces `signed_in` to `None`. On Unix, teardown
  signals the owned process group even after the direct child exits. On Windows, teardown
  attempts best-effort tree cleanup with `taskkill` and skips it when the direct child's
  exit is already confirmed. Descendants may survive. Teardown can add up to about 2
  seconds waiting for the direct child to be reaped, plus a `taskkill` round trip on
  Windows when attempted.
- **Privacy:** `ProbeReport`'s `Debug` impl redacts `version_output`, and `[probe-agents]` logs never include version output, login output, or environment values.
- **Version only:** `ProbeOptions::version_only` runs only `--version`, never the login check. Both kinds of probe use it. The default is `false`.

### Checking One Instance (`probe_profile_detailed`)

A targeted observation sets `start_failed` when a direct spawn fails or the login shell's final exec reports a failure. The shell uses a per-check marker. A CLI that starts and exits with code 126 or 127 keeps its ordinary exit outcome. If its stderr cap hides the marker, the result stays inconclusive.

Use `probe_profile_guarded` when the observed version or a live account-folder check
must authorize the login-status subprocess. The callback receives the version observation
and can skip that subprocess. Guarded version output preserves line boundaries for exact
matching and can contain startup text. Discard it after extracting the version.

Use this for an instance whose program or environment the host manages, such as an extra
account. It checks the exact program and environment that the instance's launches use:

```rust
use agent_link::agent::ProfileRegistry;
use agent_link::env::EnvPolicy;
use agent_link::probe::{ProbeOptions, ProbeTarget, probe_profile_detailed};
use agent_link::program::{ProgramOptions, find_program};

let profile = ProfileRegistry::builtin().get("claude").expect("a built-in profile");
let mut env = EnvPolicy::default();
env.set("CLAUDE_CONFIG_DIR", "/path/to/account");

// Use the same shell and working folder for the lookup and the check.
let found = find_program(profile.launchers(), &env, &ProgramOptions::default());
let target = ProbeTarget::new(found, env)
    .without_inherited(profile.api_key_env())
    .without_inherited(profile.login_storage_env());
let report = probe_profile_detailed(&*profile, &target, &ProbeOptions::default());
println!("{:?}: {:?}", report.readiness, report.sign_in_method);
```

- **Program:** pass the whole result of `find_program`, even if it failed. It's never
  searched for again, and both checks run it by its exact path, which is in each
  `ProbeObservation::executable`. The profile's launchers aren't used.
- **Missing:** readiness is `Missing` only if the lookup returned `NotFound`, on every
  platform. For any other error it's `Unknown`. Nothing runs in either case, and
  `ProbeReport::lookup_error` has the error. `NoPath` and `TildeInPath` aren't `Missing`:
  the operator has to fix `PATH`. If the program can't start, or the final step fails,
  readiness is `Unknown` too. With a login shell, that looks like a failed command, usually
  with exit code 1, 126 or 127.
- **Environment:** the check uses the instance's complete `EnvPolicy`, including
  `merge_env_into`, and the profile's `no_update_env` unless the policy sets or removes the
  name. `without_inherited` works as in `FinalEnv`. With a Unix login shell, startup files
  can't change the program, `PATH` or anything that the policy sets or removes. They can
  still change the working folder and add other variables, so the report still has
  `ShellMayOverrideContext`. `ProbeMode::Direct` and Windows set the same values directly.
  If a name can't be used, the outcome is `InvalidEnvironment`, and nothing starts. That's
  a problem with the settings, so don't show it as "not installed". It names the variable,
  but never shows a value.
- **Sign-in:** the [three-way rules](#three-way-sign-in-semantics-proberesult) above apply,
  with one difference. Startup files print before both checks, so signed-out text doesn't
  count if the version check printed it too. "You are not logged into any GitHub hosts"
  matches Codex's signed-out text, for example. **Text that startup files print only before
  the login check can still be mistaken for its answer.**
- **Processes left running:** on Unix, a check doesn't wait for a process that a startup
  file or the CLI leaves running, beyond a short grace period for the output to close.
  A captured model list command uses the same grace period. After the program exits,
  the check waits up to 0.2 seconds before it signals the
  process group, and then up to 0.5 seconds more. Neither wait goes past the timeout. **A
  process that moved to another group or session isn't killed.** The grouped probes still
  wait for the output to close, and so does every check on Windows.
- **Output that was cut short:** if the output was still open when the group was killed,
  `ProbeObservation::output_cut_short` is set. A process that only keeps the output open
  loses nothing. But one that passes it on, like `tee`, can be too slow, and then the end
  is missing. The check can't tell these apart, so **it doesn't use a last line that has no
  line ending**. A version in `version_output` is then whole or missing, never a part that
  reads as another version. A CLI that prints its version with no line ending is read as
  usual, unless a process keeps its output open. Startup text that's missing from the
  version check's output can't be recognised in the login check's output.
- **Limits:** each check has its own timeout, and each output stream keeps up to 8 KiB.
  `version_output` includes anything that the login shell and its startup files print.
- **Tests:** Bash 3.2, Bash 5.3 and Zsh 5.9 on macOS. Fish isn't installed there, so its
  tests were skipped. Nothing has been run on Linux or Windows. The limits of the
  [final environment](#keeping-the-final-environment-final_env) also apply.

### Sign-In Types (`SignInMethod`)

`ProbeReport::sign_in_method` shows how an account is signed in, if that's known. Both kinds
of probe set it. It's one of a fixed list and never includes an email address, plan,
organisation or any other login output:

| Type | CLI | Exact output | Evidence |
| --- | --- | --- | --- |
| `ClaudeAi` | Claude | JSON on stdout with `"loggedIn": true` and `"authMethod": "claude.ai"` | [2.1.332](../tests/fixtures/sign-in/README.md) |
| `ChatGpt` | Codex | The line `Logged in using ChatGPT` on stderr | [0.172.0](../tests/fixtures/sign-in/README.md) |
| `Unknown` | Any | Anything else | — |

- **Only confirmed types are listed.** The CLIs' sources name others, but no check has
  confirmed them, so they're `Unknown`. `Unknown` never means signed out. Use
  `ProbeResult::signed_in` for that.
- The login check must exit with code 0, and its whole output must be read. A cut-off line
  or JSON object doesn't count, and neither does output over the limit or that isn't UTF-8.
- The last object in stdout must be valid JSON as a whole, or none of its fields count.
  JSON fields must be at its top level, and appear only once.
  If any name there has an escape, such as `\u004d`, the object doesn't count, because it
  could repeat a field. Text before the object is ignored, because startup files can print.
  An error line counts only if it matches exactly.
- With `probe_profile_detailed`, text doesn't count if the version check printed it too.
- Codex prints part of an API key with its sign-in status, so that line is never kept.
- Profiles list this output in `AgentProfile::sign_in_markers` as fixed data, and only the
  probe compares it, so **profile code never gets login output**. The output is dropped as
  soon as it has been read. If markers for two types match, the type is `Unknown`.

### Looking Up Models (`probe_models`)

Enable `probe-models` to ask one instance's agent which models it offers. **A lookup never
sends a prompt, starts a conversation or signs in.** It's a separate feature, so that
`probe` doesn't need the Claude and Codex adapters.

```rust
use agent_link::agent::ProfileRegistry;
use agent_link::env::EnvPolicy;
use agent_link::probe::{ModelProbeOptions, ProbeTarget, probe_models};
use agent_link::program::{ProgramOptions, find_program};

let profile = ProfileRegistry::builtin().get("codex").expect("a built-in profile");
let env = EnvPolicy::default();
// Use the same shell for both. Call this on a worker thread, never on a UI thread.
let found = find_program(profile.launchers(), &env, &ProgramOptions::default());
let target = ProbeTarget::new(found, env);
match probe_models(&*profile, &target, &ModelProbeOptions::default()) {
    Ok(list) => println!("{:?}: {}", list.source, list.models.len()),
    Err(error) => println!("no list: {error}"),
}
```

It takes the same [target](#checking-one-instance-probe_profile_detailed) as a status check.
The profile's ID chooses the lookup:

| Profile ID | What runs | What's read | `ModelInfo::id` | Also reported |
| --- | --- | --- | --- | --- |
| `claude` | A stream-json session with `--safe-mode` | The response to `initialize` | `value` | Label and efforts |
| `codex` | `app-server`, with no thread | Every page of `model/list` | `model` | Label, efforts, default effort and default model |
| `opencode` | `models --standalone`, with `OPENCODE_CONFIG_PROJECT_DISABLE=1` | stdout | `provider/model` | — |
| `pi` | `--list-models --no-extensions` | stdout | `provider/model` | — |
| `antigravity` | `models` | stdout | The first column | Label |
| Any other, such as `cursor` | Nothing | Nothing | — | — |

- **Source:** `ModelList::source` is `Cli` for a list from the agent, which always has at
  least one model. It's `Fallback` for an agent with no lookup. That list is empty, even if
  the program is missing: use the agent's default model, or let the operator enter one.
- **Only what the agent reports:** nothing is guessed. `efforts` is `None` if the agent
  doesn't say, and empty if it says that there are none. `is_default` can also be `false`
  because the agent doesn't say. Models stay in the agent's order. If an ID is there more
  than once, only the first is kept. `ModelChoice` accepts every ID and effort, but **that
  doesn't mean that every kind of launch can apply them**: see
  [RPC launches](rpc-and-native-adapters.md#choosing-the-program-model-and-extra-arguments).
- **Program and environment:** the same rules as for a status check, including
  `no_update_env` and the [final environment](#keeping-the-final-environment-final_env). A
  lookup always uses the login shell on Unix, as RPC launches do, and never searches for the
  program. Claude and Codex use their own permission settings, because a lookup doesn't need
  full access. **The live tests of these lookups used full access, so this hasn't been
  tested live.**
- **Folder:** each lookup runs in a new empty folder that only this user can open, and that
  is removed at the end. **That isn't enough by itself.** Agents can also read settings, and
  run code, from the folders above it: a live test showed that OpenCode runs plugins from
  the folder above.
  - On Unix, the folder is only created where this user or root owns every folder above it,
    and nobody else can write to any of them. A sticky bit isn't enough, because it doesn't
    stop anyone from adding files. Lookups try the temp folder (`TMPDIR`), and then
    `XDG_RUNTIME_DIR`. **If neither is safe, the error is `FolderUnavailable`.** On Linux, a
    service or container that has only `/tmp` needs one of the two to be set.
  - It's never created in the home folder unless one of those two is there. Agents would
    read that folder's settings as a project's.
  - **If the temp folder is inside a project, agents can still use that project's
    settings.** The exceptions are OpenCode's project config, which is turned off, and what
    the options below turn off.
  - Only the owner and permission bits are checked, not access control lists. Windows folder
    permissions aren't checked at all, and its temp folder is usually inside the user's own
    folder. A startup file can still change to another folder.
- **Isolation:** only [options shown to work](agent-launch-validation.md#model-lookup) are
  used. `--safe-mode` turns off Claude's hooks and MCP servers, except hooks from an
  administrator. `--no-extensions` turns off Pi's extensions, so **models that come only
  from them can be missing**. `--standalone` keeps OpenCode from starting its shared
  background service. `OPENCODE_CONFIG_PROJECT_DISABLE=1` keeps it from running plugins in
  the folders above. **It's always set for OpenCode, even if the target sets or removes it,**
  and startup files can't change it. **The CLIs can still run anything else that a user has set up, and
  nothing shows that saved history is turned off.**
- **Time and cleanup:** the whole lookup shares one deadline, 30 seconds by default, with
  additional time for teardown. On Unix, teardown signals the owned process group even
  after the direct child exits. Descendants that move to another process group or session
  can survive. Captured list commands give output pipes only a short grace period to
  close after the direct child exits. If another process was relaying output, complete
  rows can be missing. A partial final row makes the lookup fail.
  On Windows, teardown attempts a best-effort process-tree kill and skips it when the
  direct child's exit is already confirmed. Descendants can outlive the lookup.
  Captured list commands wait up to the deadline for both output pipes to close.
  The [Claude](rpc-and-native-adapters.md#launch--lifecycle-claudesession) and
  [Codex](rpc-and-native-adapters.md#lifecycle--methods-codexappserver) lookups close their
  native RPC sessions.
- **Limits:** stdout can be up to 1 MiB. For Claude and Codex, that covers everything they
  print, not only one message or page. Nothing over the limit is parsed. Stderr is never
  read for a list. There can be up to 1,000 different models, and up to 20 Codex pages. **An
  agent that lists more, such as OpenCode with many providers, gives an error.**
- **Errors:** if any part can't be read, the result is an error, and never an empty list or
  the part before the problem. Unknown JSON fields are ignored, but a known field with the
  wrong type isn't. Nor are names that a launch would refuse, or control characters.

  | `ModelProbeError` | Meaning |
  | --- | --- |
  | `ProgramMissing` | The program lookup returned `NotFound` |
  | `ProgramLookupFailed` | The program lookup failed in another way. Its error is in `ProbeTarget::program` |
  | `InvalidEnvironment` | A variable name can't be used. Show this as a settings problem |
  | `InvalidCommand` | The program's path can't be used |
  | `FolderUnavailable` | The private folder couldn't be created, or there's no safe place for it |
  | `StartFailed` | The process, or the login shell, couldn't start |
  | `TimedOut` | It didn't finish before the deadline |
  | `Failed` | The agent ended early, or a list command failed. With a login shell, this includes a program that can't start |
  | `Refused` | Claude or Codex answered with an error |
  | `NoModels` | The agent has none. Pi says so as text, and OpenCode prints nothing. Both exit with 0. If OpenCode's output was cut short, it's `Unreadable` instead |
  | `Unreadable` | The output doesn't fit the known format, or isn't UTF-8 |
  | `OutputTooLarge`, `TooManyModels`, `TooManyPages` | A limit was reached |
  | `RepeatedCursor` | Codex repeated a page cursor, so its pages would never end |
  | `ProfilePanicked` | A profile method panicked |

- **Startup files that print to stdout make the lookup fail** with `Unreadable`, because
  their text can hold account details. The native adapters' sessions fail then too. **A line
  that fits the list's format can still be read as a model.** For OpenCode, that's any
  line with a `/` and no spaces, unless the `/` is first or last.
- **One OpenCode ID with a space makes its whole list `Unreadable`.** That rule keeps out
  most startup text. Whether real IDs can have spaces isn't known, because the live check
  of the format allows them. A launch accepts an ID that's entered by hand.
- **Line endings:** OpenCode's lines can all end with `\n`, or all with `\r\n`, which its
  code uses on Windows. Pi's and Antigravity's must end with `\n`, because their Windows
  output isn't known.
- **Privacy:** only the fields of `ModelInfo` are kept. Errors, logs and `Debug` never
  include any output. `Debug` hides the models and how many there are, because they can show
  an account's plan and providers. `[probe-models]` log lines have the profile's ID, the
  result and the time taken. Claude and Codex lookups also write the usual RPC messages.
- **Evidence:** the formats come from live lookups on macOS, but
  [every value in the samples is made up](../tests/fixtures/model-lookup/README.md). **This
  code has only been tested with those samples and scripted agents, on macOS.** Nothing has
  been run on Linux or Windows. Bash 3.2, Bash 5.3 and Zsh 5.9 were tested as login shells,
  but not Fish, because it isn't installed there.

### Saving and Sending Results (`serde`)

The optional `serde` feature adds `Serialize` and `Deserialize` to these types only. The
first three are fixed values with no text from a CLI, so saving them can't keep account
details. **Model lists hold names from the agent's list,** which can show an account's plan
and providers, but nothing else from its output:

| Type | Feature | Format |
| --- | --- | --- |
| `agent::SignInMethod` (also `probe::SignInMethod`) | `agent` | `"claude_ai"`, `"chatgpt"` or `"unknown"`. Any other text is read as `unknown`, so a type from a newer version doesn't cause an error |
| `probe::RuntimeReadiness` | `probe` | `"available"`, `"missing"`, `"unsupported"`, `"untested"` or `"unknown"` |
| `probe::ProbeResult` | `probe` | `{"installed": true, "signed_in": null}`, where `signed_in` can also be `true` or `false` |
| `probe::ModelProbeError` | `probe-models` | Its name, such as `"timed_out"`. It never has any output |
| `probe::ModelSource` | `probe-models` | `"cli"` or `"fallback"` |
| `probe::ModelInfo` | `probe-models` | `{"id": "…", "label": null, "efforts": ["low"], "default_effort": null, "is_default": false}`. Only `id` is needed to read one |
| `probe::ModelList` | `probe-models` | `{"source": "cli", "models": […]}` |

**Reading a saved list doesn't check its names or limits again.** The launch still checks the
model and effort that it's given. Except for `SignInMethod`, an unknown name is an error.

**No other type gets it.** `Permissions`, `RpcLaunch`, `LaunchPlan` and `ProbeTarget` can
hold secrets. `ProbeReport` has the version output, which can also include what startup
files print. `ProbeObservation` and `ProbeOutcome` can have paths and names that the
operator entered. Copy what you need from them into your own types.

---

## Diagnostic Tracing & Privacy

- **PTY Agent Controller:** logs `[agent-link:<id>]` trace lines at `info` when `AgentSpec::trace` is `Some(true)`, or when `None` and `AGENT_LINK_TRACE=1` or `cfg!(debug_assertions)`.
- **RPC & Native Adapters:** `RpcSpawnSpec::trace` and `trace_stderr` default to `false`. `trace: true` logs payloads, stderr, and command arguments (truncated to 400 chars). `trace_stderr: true` logs stderr alone; it does not enable argument, stdin or stdout logging. Stderr may contain secrets with either opt-in; leave both disabled unless needed for diagnosis.
