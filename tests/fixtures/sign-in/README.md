# Sign-in status samples

Recorded on November 29, 2026, on macOS 26.3.1 arm64 by the ignored tests in
[`evidence_live.rs`](../../evidence_live.rs). Each test checked one installed, signed-in
CLI once. [Results and limits](../../../docs/agent-launch-validation.md)

| File | CLI | Test | Source |
| --- | --- | --- | --- |
| `claude-2.1.332.json` | Claude 2.1.332 | `claude_sign_in_status` | `claude auth status`, JSON on stdout, exit code 0 |
| `codex-0.172.0.txt` | Codex 0.172.0 | `codex_sign_in_status` | `codex login status`, a line on stderr |

## Sanitising

The tests kept raw output in memory. They compared it with a fixed list and wrote these
files from the matching entries, **without copying any of the output**.

- **Claude:** only `loggedIn` and `authMethod` are kept. Every other field, including
  account details, is removed. Keys are sorted, and the spacing isn't Claude's.
- **Codex:** only a complete line that exactly matches fixed text is accepted. The one
  exception is `API key configured - `, where Codex adds part of the key. Only the fixed
  text would be saved. This sample isn't an API-key sign-in.

The tests also recognise other fixed text from the Codex 0.172.0 source and other Claude
values. **These samples confirm only `claude.ai` and `Logged in using ChatGPT`.** Treat
anything else as unknown until it has been confirmed. Never treat unknown output as signed
out.
