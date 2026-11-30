# Google Antigravity CLI validation

The `antigravity` profile resolves the `agy` executable. Structured stdio uses
`agy acp` through the existing `AcpClient`. The checks below used Antigravity CLI
1.5.17 on macOS arm64 on 2026-11-27. They used isolated temporary homes and
workspaces, a cleared environment, and outbound connections restricted to loopback.
The signed-out case had an empty home. Model turns used a dummy `GEMINI_API_KEY`
and a scripted Gemini API peer named by `GOOGLE_GEMINI_BASE_URL`. The observations
cover this binary and this local test context. Cloud sign-in, real model behavior,
and native Linux and Windows behavior remain unverified.
[Google's ACP guide](https://antigravity.google/docs/ide/extensions/acp/)

| Operation | Observation |
| --- | --- |
| Initialize and authentication | The server identified itself as Antigravity ACP Server 1.5.17 and negotiated protocol version 1 even while signed out. Signed-out `session/new` returned native error `-32000` (`Authentication required`). |
| Prompt and completion | With the local peer, the adapter delivered `PONG` as portable text, published a completed turn, and settled the prompt ticket with `stopReason: "end_turn"`. |
| Exact-session restore | Fresh ACP processes resumed and loaded the exact ID issued by the initial process. This verifies request success and session identity. Replay contents and restored model context remain unverified. |
| Cancellation | With the peer holding a model request open, the cancel ticket reported `Written` and the original prompt ticket returned `stopReason: "cancelled"`. |
| Native permissions | An attempted workspace write requested `allow_once` or `reject_once`; choosing `reject_once` left the file absent. |
| Unattended permissions | The same scripted write created the file with `agy acp --dangerously-skip-permissions` and no permission request. |
| MCP | The initialize response omitted `mcpCapabilities.http`. Stdio MCP was untested. The profile declares no MCP attachment mapping. |
| Raw PTY | A direct `Terminal::spawn` of `agy --dangerously-skip-permissions` at 110×32 had exact foreground ownership, enabled bracketed paste and displayed a color scheme picker. Confirming that choice exposed **Terms of Service & Data Use**, with interaction-data collection preselected. The check stopped at that screen. Ready composer and message delivery remain unverified. |

The permission, cancellation, MCP and onboarding rows record the initial feasibility
checks. The opt-in check below exercises the public profile on the same CLI version:
the installation probe with unknown sign-in, signed-out initialization and failure to
create a session, a local text turn, both exact-session restore operations, and the
raw PTY color scheme screen. The smoke check sends no onboarding input.

```sh
python3 scripts/check_antigravity_acp.py --agy /absolute/path/to/agy
```

Run from a source checkout on macOS arm64 with Python 3, Cargo, the installed CLI
1.5.17 and `/usr/bin/sandbox-exec`. The runner gives Cargo a build deadline and runs
the compiled test directly under a separate deadline. It starts a loopback peer,
creates disposable home and workspace directories, and runs `agy` with outbound
access limited to the peer and subprocess creation denied. The test uses a dummy
credential and disables ACP telemetry. Each launcher watches its own CLI child so
the runner can confirm it has exited before closing the peer and removing the
temporary directories, even if the Rust test is killed. Ordinary tests use offline
fixtures and leave this check ignored.

SIGTERM and Ctrl-C cancel the runner with a nonzero exit code after cleaning up
the active build or test and its isolated files.

Append `--inject-hang` to check timeout cleanup. The test deliberately hangs with
ACP and PTY sessions open. The runner kills the test, confirms CLI teardown, and
verifies that the temporary directory was removed.

## Models, effort and modes (1.5.20)

On 2026-11-30, a one-off program used this library's Antigravity profile and `AcpClient` to
change these settings in 1.5.20 on macOS arm64. **The program isn't in this repository**,
and the check above doesn't cover these changes.

It ran one ACP process with full access (`--dangerously-skip-permissions`) and one with
`Permissions::AgentDefault`. Every `agy` process ran in a sandbox with a cleared
environment, a dummy `GEMINI_API_KEY` and a new temporary home that held only
`{"modelProvider":"gemini"}`. It couldn't start other programs, use the login keychain,
read the real home folder or write outside its own folder. It could connect only to one
loopback port, where a server answered every request with 404. **No prompt was sent.** The
version came from the ACP handshake, so no version check ran outside the sandbox.

Both processes gave the same results:

| Operation | Observation |
| --- | --- |
| New session | It offered `model`, `thought_level` (effort) and `mode` options, all of type `select`. It also offered the modes `default`, `accept-edits` and `plan`. **The mode was `default` even with `--dangerously-skip-permissions`, so it doesn't show whether a session has full access.** |
| Change the model | Three other models and the original one were accepted. Each answer had the whole list. **The efforts changed with the model**: `low` and `high` for `gemini-3.1-pro`, and also `medium` and `xhigh` for `gemini-4-neon`. |
| Change the effort | For `gemini-3.1-pro`, `high` and then `low` were accepted. |
| Change the mode | Each mode was accepted, both with the `mode` option and with `session/set_mode`. Both ways, Antigravity sent updates for the modes and for the config options, so the two matched. |
| Choices that weren't offered | An unknown mode and an unknown model returned `AcpError::NotOffered`. |

Each change matched the snapshot. The server got no requests, the `agy` file and the real
`~/.gemini` folder didn't change, and no process was left running.

**This shows that Antigravity accepts and reports these changes. It doesn't show that a
prompt uses them**, what a mode allows, or how a mode works with
`--dangerously-skip-permissions`. It didn't use a real account, whose models can differ,
and it didn't test restored sessions or changes during a prompt. The launches set
`AGY_CLI_DISABLE_AUTO_UPDATE=true`, but **the sandbox blocks updates anyway, so this
doesn't show that the variable does**.
