# Agent launch evidence

This page records how five installed, signed-in agent CLIs behave when launched without
a terminal. The tests ran on **November 29, 2026, on macOS 26.3.1 arm64**
(`macos-aarch64`), except for the sixth round, which ran on November 30. **These results apply only to the versions listed here.** Other
versions and platforms haven't been tested. Only one result is also in a profile's
compatibility metadata: Claude's resume order with `--safe-mode`.

The ignored tests in `tests/evidence_live.rs` produced these results. They now print only
fixed result labels, the platform, numeric versions, and what the sandboxed key tests
count themselves. CLI output stays in memory. The
[model lookup samples](../tests/fixtures/model-lookup/README.md) are made up. Only their
formats come from real output: key names, value types, fields that can be missing,
separators, columns and headers. **Nothing in them shows which models, providers or plans
the account has, and the tests can't save anything from a list.** The
[sign-in samples](../tests/fixtures/sign-in/README.md) contain only fixed text.

After each of three reviews, some tests ran again on the same day with corrected code. A
new OpenCode test was added later that day, and another the next day. The CLI versions
didn't change between these rounds.

- **Second round:** all Codex threads, OpenCode's four permission results and the options
  it offers, and all three Antigravity key tests. One key test was new. It also included
  some model lookups, but the fourth round replaced their results.
  The Codex thread test had to run twice, because several processes shared a folder the
  first time. Only its second result is used, and both gave the same labels.
- **Third round:** Claude's `--autocompact` test, and OpenCode's ACP protocol, session
  restore, and model and effort controls.
- **Fourth round:** all five model lookups.
- **Fifth round:** the new OpenCode test of `OPENCODE_CONFIG_CONTENT`, run twice. The first
  run's subagent control didn't ask, so it couldn't show anything about subagents. Both
  runs are [recorded below](#opencode-sessions).
- **Sixth round, on November 30:** the new OpenCode test of a plugin in the folder above,
  run once. It [looked up models twice](#model-lookup) and sent no prompt.

Every other result comes from the first round. [Some tests have changed since they last
ran](#changes-since-the-tests-ran). The [finished app paths](#finished-app-paths) were
tested separately, on December 4, through a host's own drivers. The
[separate accounts](#separate-accounts) test ran on December 5.

## How the tests ran

- **Program:** the installed CLI, checked with `--version` before and after each test. A
  test fails if the version changes.
- **Environment:** children inherit only a short list of basic variables. Most tests then
  run the login shell's startup files, as a normal launch does. Nothing set by an agent
  session or a terminal manager reaches the child.
- **Updates:** Claude ran with `DISABLE_AUTOUPDATER=1`, and Antigravity with
  `AGY_CLI_DISABLE_AUTO_UPDATE=true`. The vendors document both. From the third
  round on, every OpenCode process, including `--version`, ran with
  `OPENCODE_DISABLE_AUTOUPDATE=1`. Reading the 2.4.2 binary shows that it supports the
  variable: it skips its update check if the value is `1` or `true`. OpenCode's V2 docs
  don't mention it, and the first two rounds didn't use it. The V2 docs describe only
  a saved setting, `update`, which defaults to `notify`. The tests don't read settings, so
  the value in use isn't known. Codex and Pi ran unchanged. The settings found for them
  only turn off update checks.
- **Folder:** each agent process started in a new, empty folder that only the user can
  open, except that resumed Claude and OpenCode sessions reuse their first folder. Codex
  resumes each used a new folder, and so did OpenCode's test with a made-up session ID.
  Some tests add harmless test files.
- **Processes:** only one agent command runs at a time, and every step has a deadline.
  Now, if a whole step doesn't fit in the test's overall limit, the test stops with
  `no-answer-before-deadline`. Each limit is long enough for all of the test's steps.
  Each test follows everything it starts, including helpers in other process groups.
  Closing a session kills its main process group. After that, every other followed process
  ended by itself, and none was left running. A helper that starts and detaches between
  two checks, 5 ms apart, could be missed.
- **Access:** agent sessions used the profile's full-access setting. **OpenCode 2.4.2
  appears to ignore its setting,** as explained [below](#opencode-sessions), so its
  sessions probably used its default policy, except in the fifth round, which tested
  another setting. Each of its permission tests also ran without any setting. Tests
  answered every permission request the adapter gave them with ACP's `cancelled` outcome.
  They never chose one of the offered options. The adapter itself refuses other requests,
  including ones for another session. **The first two rounds didn't count those, so their
  results can't rule out hidden requests.** The tests now count them, and can't print
  `covered` if there were any. The fifth round had none. **Full access isn't a sandbox.**

Antigravity updated itself from 1.5.19 to 1.5.20 before any of its tests ran, so there are
no results for 1.5.19.

## Results

Where a row lists several results, each one starts with the name the test prints.
`completed` means that the action worked. For an OpenCode turn, it means only that the
turn ended with ACP's `end_turn`. `max_tokens`, `max_turn_requests`, `refusal` and
`cancelled` are printed as they are, and any other reason is `other-stop-reason`.
`not-proven` means the test couldn't show the effect; it doesn't mean the option doesn't
work. `none` means that the help lists no such option. If Claude mentions `--autocompact`
without plainly saying that it's ignored or rejected, or if the log cut an stderr line
short, the result is `inconclusive`. Stderr lines over 64 KiB are dropped without being
logged, so the test can't notice a mention in one.

### Model lookup

No lookup sent a prompt. Codex started no thread. These results say nothing about which
models, providers or plans an account has.

| CLI | Platform | Action | Result | Meaning or safe choice |
| --- | --- | --- | --- | --- |
| Claude 2.1.332 | macos-aarch64 | Read `models` from the `initialize` response | `completed`, `known-format: yes` | The effort fields can be missing. |
| Claude 2.1.332 | macos-aarch64 | Lookup with a marker `SessionStart` hook | `hook-without-option: started`, `hook-with-safe-mode: not-observed` | Use `--safe-mode`. The marker wasn't seen during the full 5-second wait. Hooks set by an administrator's policy can still run. |
| Claude 2.1.332 | macos-aarch64 | Lookup with a marker MCP server | `mcp-without-option: started`, `mcp-with-safe-mode: not-observed` | Use `--safe-mode`. The marker wasn't seen during the same wait. |
| Claude 2.1.332 | macos-aarch64 | Lookup with `CLAUDE_CODE_SKIP_PROMPT_HISTORY=1` | `not-proven` | The lookup works with it. History files are never read, so don't claim that nothing is saved. |
| Codex 0.172.0 | macos-aarch64 | `initialize`, then `model/list` pages | `completed`, `known-format: yes` | Follow each `nextCursor` until it is `null`. Don't interpret its text. |
| Codex 0.172.0 | macos-aarch64 | Lookup with a marker MCP server, compared with a new thread. Both stay open for up to 10 seconds while waiting for it | `mcp-during-lookup: not-observed`, `mcp-with-thread: started` | The server wasn't seen during the full 10-second wait. The same server did start with a thread. This doesn't show what happens after 10 seconds. |
| Codex 0.172.0 | macos-aarch64 | Lookup with `-c features.hooks=false` | `not-proven` | The lookup works with it. |
| Codex 0.172.0 | macos-aarch64 | Lookup with `-c history.persistence="none"` | `not-proven` | The lookup works with it. |
| OpenCode 2.4.2 | macos-aarch64 | `opencode models --standalone` | `completed`, `known-format: yes` | **Always use `--standalone`.** Without it, OpenCode can start its shared background service, which keeps running. Each line is `provider/model`. A model name could contain another `/`, so split at the first one. |
| OpenCode 2.4.2 | macos-aarch64 | Lookup in an empty folder, with a marker plugin in `.opencode/plugin/` in the folder above | `parent-plugin-without-option: started`, `parent-plugin-with-project-disable: not-observed`, `known-format: yes` | **An empty folder isn't enough. By default, OpenCode runs plugins from the folder above, even for `models`.** Always set `OPENCODE_CONFIG_PROJECT_DISABLE=1`. Reading the 2.4.2 binary shows that it searches every folder up to `/`, but the test had only one above. The marker was checked once the command had ended. |
| OpenCode 2.4.2 | macos-aarch64 | Turn off hooks, MCP and saved history during lookup | `none` | The user's own plugins, MCP servers and saved data may still be used. |
| Pi 1.7.0 | macos-aarch64 | `pi --list-models` | `completed`, `known-format: yes` | No labels, efforts or defaults are shown. |
| Pi 1.7.0 | macos-aarch64 | Lookup with a marker extension, which is how Pi adds hooks | `extension-without-option: started`, `extension-with-no-extensions: not-observed` | Use `--no-extensions`. Models that come only from extensions may then be missing. |
| Pi 1.7.0 | macos-aarch64 | Lookup with `--no-mcp` | `not-proven` | The lookup works with it. |
| Pi 1.7.0 | macos-aarch64 | Lookup with `--no-session` | `not-proven` | The lookup works with it. |
| Antigravity 1.5.20 | macos-aarch64 | `agy models` | `completed`, `stderr-empty: no`, `known-format: yes` | Read only stdout. Each line is a model, one tab and a label. Efforts and defaults aren't separate fields. |
| Antigravity 1.5.20 | macos-aarch64 | Turn off hooks, MCP and saved history during lookup | `none` | They may still be used. |

### Claude sessions

| CLI | Platform | Action | Result | Meaning or safe choice |
| --- | --- | --- | --- | --- |
| Claude 2.1.332 | macos-aarch64 | Resume with normal settings; send nothing for up to 15 seconds after it is ready | `strict-id-without-input: before-input`, `strict-id-frame: system-hook` | The expected ID came from a hook event, so this depends on the user's settings. **Don't treat it as Claude's general order.** |
| Claude 2.1.332 | macos-aarch64 | Resume with `--safe-mode`; send nothing for 15 seconds after it is ready | `strict-id-without-input: not-observed` | In safe mode, no ID arrived during the wait. |
| Claude 2.1.332 | macos-aarch64 | Resume again with `--safe-mode`, wait 15 seconds, then send one message | `raw-session-id: after-first-input`, `raw-id-frame: system-session-state`, `raw-id-match: matched`, `raw-turn: completed` | **In safe mode, the order is `after-first-input`.** There, a host may need to send its first message before it can check the ID. |
| Claude 2.1.332 | macos-aarch64 | Session with `--autocompact 100000` and one prompt | `autocompact-on-stderr: no`, `autocompact: accepted-not-reported` | The turn completed. Claude didn't mention the option on stderr or in the frames that the test checks, or report any value. **This doesn't show that it took effect.** `--help` lists it. |

In the last resume test, these frames arrived in this order, with repeats and other
kinds of frame left out: `control-response`, `system-session-state`, `system-init`,
`assistant`, `result`. The message was sent 15 seconds after the `control-response`. Safe
mode turns off hooks and other customisations, so this order is shown only for safe mode.
A `SessionStart` hook event can report the ID before any input, so hosts must accept both
orders. They must check the first ID Claude reports in either case.
[`ResumeCheck::AfterFirstInput`](rpc-and-native-adapters.md#checking-a-resumed-sessions-id-resumecheck)
does both. It was added after these tests.

### Codex threads

The user's own settings could already hold the values passed with `-c`, so a match alone
would prove nothing. The test doesn't read those settings. Instead, it first starts a
thread without any `-c` model or effort, to get the baseline. It keeps that only in memory.
It then chooses two pairs of values. Each model and effort differs from the baseline, from
the catalogue's default model and that model's default effort, from both chosen models'
default efforts, and from the other pair (`thread-choices: different`). Each pair starts
its own new thread. For the resumed thread, the saved values, the new `-c` values and the
baseline all differ, so each has its own label: `kept-saved`, `matched` or `baseline`. Any
other value is `different`. The whole test sends one short prompt.

| CLI | Platform | Action | Result | Meaning or safe choice |
| --- | --- | --- | --- | --- |
| Codex 0.172.0 | macos-aarch64 | Start two new threads, each in its own process with different `-c` values | `new-thread-1-model: matched`, `new-thread-1-effort: matched`, `new-thread-2-model: matched`, `new-thread-2-effort: matched` | New threads use `-c model` and `-c model_reasoning_effort`. Neither match was the baseline or a default. |
| Codex 0.172.0 | macos-aarch64 | Resume a thread that has had no turn | `resume-without-turn: needs-turn-first` | Codex refused this resume, but resuming another thread worked after it had a turn. |
| Codex 0.172.0 | macos-aarch64 | Resume after one turn, with the other model and effort | `resume-after-turn: passed`, `resumed-thread-id: matched`, `resumed-thread-model: kept-saved`, `resumed-thread-effort: kept-saved` | **Resumed threads keep their saved model and effort, not the `-c` values or the baseline.** To change them, send the values in the thread parameters. These tests didn't try that. |

### OpenCode sessions

OpenCode 2.x's default rules ask before reading most `*.env` files, so these tests read a
harmless `sample.env` in the private folder. The default rules don't ask before file
creation or shell commands, so those can't show whether full access works.

**OpenCode 2.4.2 appears to ignore the profile's `OPENCODE_PERMISSION` variable.** This
comes from reading the binary, not from a live test: the binary doesn't contain that
name. So the full-access runs probably used the default policy, and can't show what full
access does for subagents. The main-session test still shows that this setting doesn't
give full access.

**`OPENCODE_CONFIG_CONTENT` gave full access in both the main session and a subagent.**
The test set it to this exact value, only for the process being tested. It didn't use the
profile's setting:

```json
{"permissions":[{"action":"*","resource":"*","effect":"allow"}]}
```

OpenCode's V2 [permissions docs](https://opencode.ai/docs/permissions/) define these rules.
`*` matches anything, and the last matching rule wins. The V2 permissions, config and
migration pages don't mention the variable, but the 2.4.2 binary reads it as
configuration. **Other rules can still override this one.**
The V2 docs say that global rules are added after lower-priority ones, that agent rules
come last, and that managed settings have the highest precedence. The test doesn't read any
settings, so it can't show which rules apply on another computer. It tested only file reads,
and only with the built-in subagent that the prompt asks for.

| CLI | Platform | Action | Result | Meaning or safe choice |
| --- | --- | --- | --- | --- |
| OpenCode 2.4.2 | macos-aarch64 | Read the file with the default policy | `default-read-request: requested`, `default-value-returned: no`, `default-turn: cancelled` | This action does need approval. After the test's `cancelled` answer, the turn ended as `cancelled`, not completed. The answer may be why. Choosing `reject_once` wasn't tested. |
| OpenCode 2.4.2 | macos-aarch64 | Read the file with the profile's full-access setting | `full-access-read-request: requested`, `full-access-value-returned: no`, `full-access-turn: cancelled`, `full-access: not-covered` | **The profile's `OPENCODE_PERMISSION` value doesn't give full access in the main session.** `agent-link-config` app sessions on 2.0 and later add the `OPENCODE_CONFIG_CONTENT` rule below instead. [Starting an instance](workspace-crates.md#starting-an-instance) |
| OpenCode 2.4.2 | macos-aarch64 | Inspect the permission request's options | `allow_once`, `allow_always`, `reject_once`, in that order | Requests use ACP `session/request_permission`. Choose an option by its kind, not its position. |
| OpenCode 2.4.2 | macos-aarch64 | Ask a subagent to read the file, with the default policy | `default-read-request: forwarded-from-child`, `default-value-returned: no`, `default-turn: completed` | The one request was for a read, and its `toolCall` had `_meta["opencode/child-session"]`. After the same answer, this turn still ended with `end_turn`, **so a completed turn can include a refused request.** |
| OpenCode 2.4.2 | macos-aarch64 | Ask a subagent to read the file, with the same setting | `full-access-read-request: forwarded-from-child`, `full-access-value-returned: no`, `full-access-turn: completed`, `full-access: not-proven` | **This doesn't show what full access does for subagents.** Again, the one request was the subagent's read. See the note on `value-returned` below. Keep a turn deadline in case a request isn't forwarded. |
| OpenCode 2.4.2 | macos-aarch64 | Main session with `OPENCODE_CONFIG_CONTENT`, compared with the default policy. Both runs gave the same results | `default-read-request: requested`, `default-value-returned: no`, `default-turn: cancelled`; then `full-access-requests: none`, `full-access-refused-by-adapter: none`, `full-access-value-returned: yes`, `full-access-turn: completed`, `full-access-reader: main-session`, `full-access: covered` | **The setting gives the main session full access for this read.** By default, OpenCode asked. With the setting, the session's own read tool returned the file without any request. |
| OpenCode 2.4.2 | macos-aarch64 | Subagent with `OPENCODE_CONFIG_CONTENT`, compared with the default policy, second run | `default-read-request: forwarded-from-child`, `default-value-returned: no`, `default-turn: completed`; then `full-access-requests: none`, `full-access-refused-by-adapter: none`, `full-access-value-returned: yes`, `full-access-turn: completed`, `full-access-reader: subagent`, `full-access: covered` | **The setting gives a direct subagent full access for this read.** The subagent's own read tool returned the file, and the main session used only its subagent tool. |
| OpenCode 2.4.2 | macos-aarch64 | The same subagent test, first run | `default-requests: none`, `default-read-request: not-observed`, `default-value-returned: no`, `default-turn: completed`, `full-access: not-proven` | The control didn't ask, so the test didn't try the setting. **This isn't evidence against it.** The model may not have made the read call that time, so a subagent control must ask before its result means anything. |
| OpenCode 2.4.2 | macos-aarch64 | Initialize ACP | `acp-protocol-version: 1`, `session-resume: advertised`, `session-load: advertised` | `opencode acp` starts its own private server, in a separate process. |
| OpenCode 2.4.2 | macos-aarch64 | Restore the exact session, without a prompt | `resume-without-turn: passed`, `load-same-session: passed`, `resume-made-up-id: rejected` | Both methods accept the exact ID. OpenCode's docs require the session's own folder, which the test reused. The made-up ID was tried in its own new folder. |
| OpenCode 2.4.2 | macos-aarch64 | Check ACP model and effort controls | `model-config-option: offered`, `effort-config-option: offered`, `models-state: not-advertised` | Both are `configOptions`. The tests didn't change either, so leave these controls off until that is proven. |

**Only `full-access-reader` shows which session read the file.** The
`OPENCODE_CONFIG_CONTENT` test tracks each tool call in memory, by its ID, kind and
`_meta["opencode/child-session"]` mark. Full access counts only if the tested session's own
read call returned the file, nothing asked, and the turn ended with `end_turn`. A subagent
also counts only if the main session started it itself (`depth` is 1 and `parentID` is the
main session) and used no other tool. Anything unclear is `not-proven`. These details come
from reading the 2.4.2 binary.

**In the first two subagent rows, `value-returned` doesn't show which session read the
file.** It is `yes` if any completed call returned the value, including the main session's
own. Those rows' `full-access` results don't use it. An earlier version of this page said
that OpenCode sends a subagent's own updates only to clients that ask for them. A closer
reading of the 2.4.2 binary shows that this was wrong. Without that request, it sends the
updates of subagents started by the current prompt as ordinary `session/update` messages,
marked with `_meta["opencode/child-session"]`. Setting
`clientCapabilities._meta["opencode/child-session-updates"]` to `true` only moves them to
another notification.

The second round printed `full-access: not-covered` for the subagent, but that label needs
proof that the setting works in the main session. Without it, the result is `not-proven`,
so that is recorded here. The subagent test now checks the main session first, and can
print `not-covered` for a subagent only if full access works there.

### Antigravity sessions

The key tests ran in a sandbox with a cleared environment, a dummy `GEMINI_API_KEY` and a
new temporary home for each session. The home was empty in two tests. In the third, it
held only the setting described below. The CLI couldn't start other programs, open links,
use the login keychain, read the real home folder or write outside its own folder. Its
only allowed connections were to loopback addresses. Before starting the sandboxed CLI,
each test used a stub to check these limits, except those on opening links and using the
keychain. `/usr/bin/true` couldn't start, and a connection to a reserved address
(`192.0.2.1`) was denied. The stub's results count only if it also saves its exit code to
a file after its last check, because a program that fails can exit with any code. Each
sandboxed session used one process. No prompt was sent. Only the version checks ran
outside the sandbox.

| CLI | Platform | Action | Result | Meaning or safe choice |
| --- | --- | --- | --- | --- |
| Antigravity 1.5.20 | macos-aarch64 | Empty home: `session/new` without a key, then with it | `session-without-key: refused-authentication`, `session-with-dummy-key: refused-authentication`, `key-with-empty-home: not-proven` | This doesn't show what the key does. The sandbox also blocks Google's servers, so the key may never have been checked. |
| Antigravity 1.5.20 | macos-aarch64 | Empty home: the same, with `GOOGLE_GEMINI_BASE_URL` set to a loopback server | `session-without-key: refused-authentication`, `session-with-dummy-key: refused-authentication`, `server-requests-without-key: 0`, `server-requests-with-dummy-key: 0`, `key-with-empty-home: not-proven` | **This still doesn't show what the key does.** The CLI never contacted the server, so it never checked the key there. |
| Antigravity 1.5.20 | macos-aarch64 | Home with only `modelProvider: "gemini"`: the same, with the loopback server | `session-without-key: refused-authentication`, `session-with-dummy-key: started`, `server-requests-without-key: 0`, `server-requests-with-dummy-key: 0`, `key-with-provider-setting: works-only-with-key` | **With this setting, a session started only when the key was set.** A host would have to make sure the setting is there. The CLI never contacted the server, so this doesn't show that a real key works or that a prompt would. |
| Antigravity 1.5.20 | macos-aarch64 | In the normal signed-in home, start a session with no prompt | `acp-protocol-version: 1`, `session-resume: advertised`, `session-load: advertised` | These tests didn't restore a session. |
| Antigravity 1.5.20 | macos-aarch64 | Check ACP model and effort controls, as above | `model-config-option: offered`, `effort-config-option: offered`, `models-state: offered` | The tests didn't change either, so leave these controls off until that is proven. |

The third test put `{"modelProvider":"gemini"}` in
`.gemini/antigravity-cli/settings.json`, as the [1.5.17 check](antigravity-validation.md)
did. That was the only file in its home. The test writes it only to a new, empty temporary
home, **never to a real one**. Antigravity's public changelog also says that
`GEMINI_API_KEY` needs this setting. How a host should set it wasn't tested.

### Sign-in status

Each CLI had one status check.

| CLI | Platform | Action | Result | Meaning or safe choice |
| --- | --- | --- | --- | --- |
| Claude 2.1.332 | macos-aarch64 | `claude auth status` | `signed-in: signed-in`, `sign-in-type: claude.ai` | Read `loggedIn` and `authMethod` from the JSON on stdout. |
| Codex 0.172.0 | macos-aarch64 | `codex login status` | `status-stream: stderr`, `signed-in: signed-in`, `sign-in-type: chatgpt` | Match the whole fixed line on stderr. For API-key sign-ins, Codex also prints part of the key, so never keep the line. |

Only `claude.ai` and `chatgpt` were confirmed. Treat any other sign-in type as unknown,
and never treat unknown output as signed out.

### Separate accounts

The ignored `claude` and `codex` tests in `config/tests/separation_live.rs` (T-041) ran on
**December 5, 2026, on macOS arm64**, from the developer's own terminal, one agent at a
time. Each used `agent-link-config`'s own paths: the new account's version in a
coordinator slot, `CreateInstance` for its folder, and `resolve` and `materialize` for
every process, with the login shell and an 8-second check limit. The developer signed in
to the extra account with the app's sign-in command, using a different account from the
main one. Then one prompt (`Reply with the single word OK.`) ran in an app session with
the extra account.

| CLI | Platform | Step | Result |
| --- | --- | --- | --- |
| Claude 2.1.337 | macos-aarch64 | Before the sign-in | `main-before: signed in`, `extra-before: signed out` |
| Claude 2.1.337 | macos-aarch64 | After the sign-in | `main-after: signed in`, `extra-after: signed in` |
| Claude 2.1.337 | macos-aarch64 | Identities, from `claude auth status` | `main-identity: same`, `main-and-extra: different` |
| Claude 2.1.337 | macos-aarch64 | One prompt with the extra account | `prompt: completed`, `result: passed` |
| Codex 0.174.0 | macos-aarch64 | Before the sign-in | `main-before: signed in`, `extra-before: signed out` |
| Codex 0.174.0 | macos-aarch64 | After the sign-in | `main-after: signed in`, `extra-after: signed in` |
| Codex 0.174.0 | macos-aarch64 | One prompt with the extra account | `prompt: completed`, `result: passed` |

So both profiles record `SeparationEvidence::passed` for these versions on
`macos`/`aarch64`. **Codex's test doesn't compare identities**: `codex login status`
doesn't show the account. That its extra account was another person rests on the sign-in
alone. For Claude, the main account was the same person before and after, and the extra
account had a different email.

The first Claude run stopped at `sign-in exit` before any sign-in: the test gave
`claude auth login` the terminal as `/dev/tty`, which macOS's kqueue refuses, so Bun-built
Claude exited at once. The test now opens the terminal's own device. Each account folder
stays, and may still be signed in. **Never run a sign-out command on one without the
app's environment**, because it signs out the main account instead.

## Finished app paths

On **December 4, 2026**, on the same computer, a host app ran its own live tests through
its finished app-session drivers, settings and launches. They used these versions: Claude
2.1.337, Codex 0.172.0, OpenCode 2.4.2, Pi 1.7.0 and Antigravity 1.5.20. **Claude had
updated itself from 2.1.332**, so the Claude results above are for an older version. Each
test is one agent and one action, run alone, with a temporary database, settings and empty
working folder, the main account and the user's login shell. The host's background checks
weren't started, so only the test's own actions ran. Every run ended with no process left
(`left-running: no`) and no temporary MCP file (`mcp-files-left: no`). Replies, model
names and logs stayed in the test's memory, and only the fixed labels below were printed.

- **Prompt:** the agent was asked to reply with one word.
- **Full access:** a harmless action that would otherwise need approval, with the host's
  full-access launch. **Which tool did it wasn't recorded,** only the outcome: the file, or
  the value that only the file had. `covered` means that the action happened, the turn
  completed, and the host got no approval request, and is used only where any tool that
  could do it needs approval by default. Claude and Codex were asked to create a file in
  their empty working folder. Claude asks before shell commands and file writes by
  default, and Codex's own policy for a folder it doesn't trust is read-only with approval
  for any write ([`config/read`](../src/agent/profiles/codex.rs)). **Pi asks for nothing
  itself,** so a test extension, passed with `--extension`, asked Pi's `confirm` dialog
  before each shell command and blocked the command without a yes, as Pi's own
  `permission-gate` example does. For Pi, `covered` means that the host answered that
  dialog yes (`approved-by-app: one`) and the file was created. **For OpenCode and
  Antigravity, full access isn't proven** (`ran-unattended`): the action happened with no
  request, but it may not have needed one. OpenCode was asked to read a harmless
  `sample.env`, which its default rules ask about only for its read tool
  ([above](#opencode-sessions)). Antigravity was asked to create a file, and its default
  approval rules weren't checked.
  - **Codex first had to write outside its working folder.** In six runs, its model didn't
    create that file. It ran a command in only one of them, which ended with exit code 0.
    The thread reported `dangerFullAccess` and `never` each time. Temporary diagnostics
    printed only protocol method names, field names and these two values. Writing inside
    the folder worked.
- **Resume:** after the first turn, the idle process closed. A follow-up reopened the
  exact session (`reopened: resume`, `new-session: no`, so no recap), and the agent
  repeated a word from the first turn. Claude's reopen used
  [`ResumeCheck::AfterFirstInput`](rpc-and-native-adapters.md#checking-a-resumed-sessions-id-resumecheck).
- **Model lookup:** the host's own lookup, with its status check. It reports only how many
  models there were (`several`).
- **MCP:** a local stdio MCP server, run with the system's Python. Its one tool returns a
  random word. `completed` means that the server logged one call and the reply had the
  word.
- **Version:** each launch record's version, which comes from the host's status check,
  matched `--version` of the installed program (`record-version: matched`).

| CLI | Platform | Action | Result | Meaning or safe choice |
| --- | --- | --- | --- | --- |
| Claude 2.1.337 | macos-aarch64 | App session: prompt, full access, resume, model lookup, MCP | `prompt: completed`, `full-access: covered`, `resume: passed`, `model-lookup: listed`, `mcp-call: completed` | All passed. |
| Codex 0.172.0 | macos-aarch64 | App session: prompt, full access, resume, model lookup, MCP | `prompt: completed`, `full-access: covered`, `resume: passed`, `model-lookup: listed`, `mcp-call: completed` | All passed, with the file in the working folder. |
| OpenCode 2.4.2 | macos-aarch64 | App session: prompt, full access, resume, model lookup, MCP | `prompt: completed`, `full-access: ran-unattended` (printed as `covered` before that label was split: `action-done: yes`, `approved-by-app: none`, `refused-by-app: none`), `resume: passed`, `model-lookup: listed`, `mcp-call: completed` | All passed except full access, which isn't proven: the value was read with no request, but the tool that read it wasn't seen, so OpenCode's ask rule for `.env` files may not have applied. The launch had the `OPENCODE_CONFIG_CONTENT` rule. |
| Pi 1.7.0 | macos-aarch64 | App session: prompt, full access, resume, model lookup, MCP | `prompt: completed`, `full-access: covered`, `resume: passed`, `model-lookup: listed`, `mcp-call: completed` | All passed. Full access: `approved-by-app: one`, `refused-by-app: none`. |
| Antigravity 1.5.20 | macos-aarch64 | App session: prompt, full access, resume, model lookup | `prompt: completed`, `full-access: ran-unattended` (printed as `covered` before that label was split: `action-done: yes`, `approved-by-app: none`, `refused-by-app: none`), `resume: passed`, `model-lookup: listed` | All passed except full access, which isn't proven: the file was created with no request, but Antigravity's default approval rules weren't checked. Antigravity has no MCP. |
| Antigravity 1.5.20 | macos-aarch64 | Choose an MCP server for an app session | `mcp: refused-clearly`, `sessions-opened: none` | The host refused it with its fixed error before any process started. |
| Claude 2.1.337 | macos-aarch64 | App session with `--autocompact 300000`, from the `auto_compact_window` field | `field-in-launch: yes`, `autocompact: accepted`, `autocompact-effect: not-reported` | The turn completed. **This still doesn't show that it takes effect.** |

### Models and efforts

Each check chose a model and an effort that differ from what the same path reported
without a choice (its baseline), and from the lookup's defaults. They were compared only in
memory. **Only what the agent itself reported counts,** never that it accepted an
argument:

- **Claude app session:** Claude Code tells its model the exact model ID that it uses
  ("The exact model ID is …", in 2.1.337's system prompt), so the reply to a question
  about it is Claude's own report. Nothing in a session reports the effort.
- **Pi app session:** Pi writes the provider, model and thinking level of each assistant
  message to its session file. Only the files of the test's own folder were read.
- **Terminals:** the screen of the host's managed terminal, read through the host and
  closed right after. This is the only time that these tests opened agent terminals. The
  host's terminals answer recognised startup dialogs themselves (trust, full access, and
  Codex's update prompt, steered to *Skip*), possibly before a screen was read, so the
  check could stop only on what stayed on screen. **The developer decided that the
  terminal results stand** with this behaviour.
- **Matching is by whole ID only,** with any `[…]` suffix. A chosen name inside a longer
  reported ID, such as an alias inside the full model ID, isn't a match
  (`chosen-name-inside-an-id` says whether there was one). **An effort `matched` needs the
  lookup's default effort for the chosen model,** because a baseline of another model
  doesn't show what the chosen one would use. Claude's two checks and Pi's app session
  were first run with looser rules, and were run again once with these; the rows below
  are from the second runs, except where a row says otherwise.

| CLI | Platform | Action | Result | Meaning or safe choice |
| --- | --- | --- | --- | --- |
| Claude 2.1.337 | macos-aarch64 | App session with a chosen model and effort | `baseline-model: not-reported`, `record-choice: matched`, `model: not-reported`, `chosen-name-inside-an-id: no`, `effort: not-reported` | Neither Claude's reply without a choice nor its reply with one named a listed model by its whole ID. Nothing reports the effort. |
| Pi 1.7.0 | macos-aarch64 | App session with a chosen model and thinking level | `baseline: reported`, `candidate: refused-by-provider`, `record-choice: matched`, `model: matched`, `effort: matched` | First run. The model is used. Its thinking level was counted before an effort needed the model's default, so it isn't confirmed. Pi reported a provider error for the first model tried, and the cause wasn't recorded. The next model, of the same provider, worked. **The second run** got `baseline: reported`, then `candidate: refused-by-provider` for all three models tried, and stopped with `choice: none-usable`, so it didn't recheck the thinking level. |
| Claude 2.1.337 | macos-aarch64 | Terminal with a chosen model and effort | `checked-version: matched`, `baseline-model: reported`, `baseline-effort: ambiguous`, `model: matched`, `effort: not-reported` | The model is used. The screen didn't show one effort that the check could compare. The screen before the choice had the word `error` (`baseline-screen-error: yes`); the one after it didn't. |
| Codex 0.172.0 | macos-aarch64 | Terminal with a chosen model and effort | `baseline-model: reported`, `baseline-effort: reported`, `model: not-reported`, `effort: not-reported` | The screen had Codex's banner, but no listed model or effort near it. |
| Pi 1.7.0 | macos-aarch64 | Terminal with a chosen model and effort | `terminal: unexpected-screen` on the first screen, twice; the second run: `checked-version: matched`, `unexpected-marker: update available` | Not checked. Both times the terminal was closed at once, before any choice. On the second run, Pi's first screen said that an update was available. Pi wasn't updated. |

**No control gave `different`, so none was turned off.** The developer decided that the
controls with `not-reported` (Claude's app-session model and effort, Claude's terminal
effort, Codex's terminal model and effort) stay on. Pi's app-session thinking level isn't
confirmed, and Pi's terminal isn't checked.

## Help text for the options used

Each entry is the exact `--help` text from the version above, with line breaks and
repeated spaces removed. `<config file>` replaces a default path.

| CLI | Option or command | Help text |
| --- | --- | --- |
| Claude | `--safe-mode` | Start with all customizations (CLAUDE.md, skills, installed plugins, hooks, MCP servers, custom commands and agents, output styles, workflows, custom themes, keybindings, and more) disabled — useful for troubleshooting a broken configuration. Admin-managed (policy) settings and the hooks of managed plugins still apply. Auth, model selection, built-in tools and plugins, and permissions work normally. Sets CLAUDE_CODE_SAFE_MODE=1. |
| Claude | `--settings <file-or-json>` | Settings file or JSON string to load more settings from |
| Claude | `--mcp-config <configs...>` | Load MCP servers from JSON files or strings (space-separated) |
| Claude | `--autocompact <auto\|tokens>` | Auto-compact window size (auto, or at least 100k tokens) |
| Claude | `-r, --resume [value]` | Resume a conversation by session ID or name, or pick from a list (optionally with a search term) |
| Claude | `--permission-mode <mode>` | Permission mode to use for the session (choices: "acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan") |
| Claude | `--input-format <format>` | Input format (only works with --print): "text" (default), or "stream-json" (realtime streaming input) (choices: "text", "stream-json") |
| Claude | `--output-format <format>` | Output format (only works with --print): "text" (default), "json" (single result), or "stream-json" (realtime streaming) (choices: "text", "json", "stream-json") |
| Claude | `--verbose` | Override the verbose setting |
| Claude | `auth status [options]` | Show authentication status |
| Codex | `app-server` | [experimental] Run the app server or related tooling |
| Codex | `-c, --config <key=value>` | Override a configuration value that would otherwise be loaded from `<config file>`. Use a dotted path (`foo.bar.baz`) to override nested values. The `value` portion is parsed as TOML. If it fails to parse as TOML, the raw string is used as a literal. Examples: - `-c model="o3"` - `-c 'sandbox_permissions=["disk-full-read-access"]'` - `-c shell_environment_policy.inherit=all` |
| Codex | `login status` | Show login status |
| OpenCode | `acp` | Start an Agent Client Protocol server |
| OpenCode | `models` | List all available models |
| OpenCode | `--standalone` (with `models`) | Run with a private server instead of the background service |
| Pi | `--list-models [search]` | List available models (with optional fuzzy search) |
| Pi | `--approve, -a` | Trust project-local files for this run |
| Pi | `--no-extensions, -ne` | Disable extension discovery and built-in extensions (explicit -e paths still work) |
| Pi | `--no-mcp` | Disable built-in MCP support: no servers connect and no MCP tools |
| Pi | `--no-session` | Don't save session (ephemeral) |
| Antigravity | `acp` | Start the Agent Client Protocol (ACP) stdio server |
| Antigravity | `models` | List available models |
| Antigravity | `--dangerously-skip-permissions` (with `acp`) | Auto-approve all tool permission requests |
| Antigravity | `--disable-telemetry` (with `acp`, key tests only) | If true, disable telemetry |

`--input-format` and `--output-format` say that they work only with `--print`. Claude's
app-session launch doesn't use `--print`, and its sessions still worked.

Two variables aren't in any help text, so these descriptions come from the official docs:

- `CLAUDE_CODE_SKIP_PROMPT_HISTORY`: "Set to `1` to skip writing prompt history and
  session transcripts to disk."
- `DISABLE_AUTOUPDATER`: "Set to `1` to disable automatic background updates."

Antigravity's troubleshooting page says to set `AGY_CLI_DISABLE_AUTO_UPDATE` to `true`.

`OPENCODE_CONFIG_PROJECT_DISABLE` comes from reading the 2.4.2 binary, which uses it to turn
off project config. OpenCode's docs weren't checked. Only the value `1` was tested.

## Changes since the tests ran

Some tests have changed since they last ran. Offline tests run most of the changed code
against scripted agents, but never run these tests in full: Claude resume, sign-in status,
Antigravity's ACP controls and the Antigravity key tests. **No live run has used the
changes listed here.**

- **Claude resume, sign-in status, OpenCode's permission tests, Codex threads, and
  Antigravity's ACP controls and key tests:** these last ran in the first or second round,
  when a test's overall limit could still cut a wait short. Claude's two 15-second waits in
  safe mode weren't cut, because later steps in the same test worked, and a cut wait would
  have left them no time. No other recorded result from these tests relies on a wait
  running in full.
- **Printed rows in those tests:** whether processes had to be killed or were left running
  is now `yes` or `no`, and the number of permission requests is `none`, `one` or `several`.
  All of these were numbers before. The Claude resume test now prints one more kind of
  frame as `other`.
- **OpenCode permissions (`opencode_full_access` and `opencode_subagent_permissions`):** the
  subagent test now checks the main session first. Both now count requests that the adapter
  refuses itself, and read tool updates with the same code as the new test, which did run
  live.
- **OpenCode restore:** this last ran in the third round. If the process ends early, that
  is now `session-failed`. `not-advertised` means only that OpenCode doesn't offer the
  method. The recorded restores all got an answer.
- **Codex threads:** if Codex fails during a turn, that is now `session-failed`, not
  `no-answer-before-deadline`. The recorded turn completed.

## Known effects

The tests use real accounts and delete only their own temporary folders. The CLIs may keep:

- **Claude:** sessions from the resume tests. Claude was asked not to save history during
  the safe-mode lookups and both `--autocompact` tests, but that effect wasn't checked. It
  wasn't asked in the other lookups. Apart from the safe-mode runs, every Claude session
  also used the user's own settings, including any hooks and MCP servers.
- **Codex:** threads from every run of its thread test. Each run has one with a short
  turn.
- **OpenCode:** sessions, including those for subagents. Each run of its restore test
  saved one without a turn. The fifth round ran seven prompts, each in its own session. Its
  setting wasn't saved. The sixth round sent no prompt. Its plugin only created a file in
  its own temporary folder.
- **Antigravity:** one session with no prompt in its normal home. The sandboxed sessions
  could write only to temporary folders.
- **The finished app paths:** each test's sessions, threads and Pi session files, with
  short harmless turns. The Claude terminals could save its full-access warning choice and
  trust for their temporary folders.
- **Any CLI:** logs, caches, usage records and refreshed sign-ins.

## Not tested

- Any other version, macOS on Intel, Linux or Windows
- Whether `--autocompact`, the history settings, Codex's hook option or Pi's `--no-mcp`
  and `--no-session` take effect
- Claude's resume order with hooks off but other customisations on. Safe mode turns off
  both.
- `ResumeCheck::AfterFirstInput` with Claude 2.1.332. It was used only with 2.1.337,
  [through a host's driver](#finished-app-paths).
- Changing a resumed Codex thread's model or effort with thread parameters
- `OPENCODE_CONFIG_CONTENT` with any other action (such as edits, shell commands, web
  access or MCP), another agent or a nested subagent, together with other settings,
  managed settings or agent rules, or in a terminal
- Config, MCP servers or other kinds of plugin in the folders above OpenCode's, or a
  plugin more than one folder up. Whether the other CLIs use anything from those folders.
- Any answer to a permission request except ACP's `cancelled` outcome, including
  `reject_once`
- Changing a model or effort through ACP. A later, separate check did this
  [in a sandboxed Antigravity session](antigravity-validation.md#models-effort-and-modes-1520),
  without a prompt.
- Antigravity with a real key, a prompt using a key or its provider setting in a real home.
  Its default approval rules, without the full-access setting.
- Cursor, OpenCode and Antigravity terminals, and HTTP MCP servers. Any action in a
  terminal: the [terminal checks](#models-and-efforts) only read the first screen.
- Any sign-in type except the two listed above
- Separate accounts with any other Claude or Codex version, any other platform, an API-key
  sign-in, or any other agent. Whether Codex's extra account was another person.

## Run one check again

**These tests can use real accounts.** Run them only when live checks are explicitly
allowed, and only one at a time. For example, this test starts Codex but no thread:

```sh
AGENT_LINK_EVIDENCE_CHECK=codex_model_lookup \
AGENT_LINK_EVIDENCE_PROGRAM=/absolute/path/to/codex \
AGENT_LINK_EVIDENCE_VERSION=0.172.0 \
  cargo test --locked --all-features --test evidence_live -- \
  --ignored --exact codex_model_lookup --test-threads=1 --nocapture
```

**`AGENT_LINK_EVIDENCE_CHECK` must be the exact name of the one test to run.** Otherwise,
every ignored test stops with `not-opted-in` before it starts anything, even `--version`.
So `--ignored` without `--exact` can't run them all. `AGENT_LINK_EVIDENCE_PROGRAM` must
have the agent's usual launcher name, such as `codex`. It can be a symlink, but not to
another agent's launcher. Otherwise, the test stops with `program-unexpected` before it
starts anything.

`AGENT_LINK_EVIDENCE_VERSION` stops the test before its check if the version is different.
The version check itself still runs the CLI. Set `AGENT_LINK_EVIDENCE_SAMPLE` to a file
path to save a sign-in test's sample, which contains only fixed text. Model lookups never
save a sample. Two ignored checks start no agent, but still need
`AGENT_LINK_EVIDENCE_CHECK`: `login_shell_adds_no_agent_session_variables` and
`sandbox_blocks_programs_and_remote_connections`. The second makes one blocked connection
attempt inside the sandbox. The file's ordinary tests also start no agent. They use stubs
to check the opt-in, privacy and result rules, the formats, the environment, deadlines and
process cleanup. They also check that the saved samples are made up and fit their formats.
