# Model lookup samples

**Everything in these samples except their format is made up.** No value comes from a real
list. Their models, providers, labels, order, grouping, sizes, yes/no values, efforts,
defaults, pages and cursors, and how many of each there are, were invented without looking
at real lists. **Nothing in them shows which models, providers or plans the account has.**

They let parsers be tested against each format. To keep them obviously artificial, every
name starts with `made-up` or `Made-up`. Efforts are public words, but which model has
which ones, and in what order, is made up.

| File | CLI | Format of |
| --- | --- | --- |
| `claude-2.1.332.json` | Claude 2.1.332 | The stdout `control_response` to `initialize`, with `--safe-mode` |
| `codex-0.172.0.json` | Codex 0.172.0 | An array of the `result` of each `model/list` response on stdout, one per page |
| `opencode-2.4.2.txt` | OpenCode 2.4.2 | stdout of `opencode models --standalone` |
| `pi-1.7.0.txt` | Pi 1.7.0 | stdout of `pi --list-models --approve --no-extensions --no-mcp --no-session` |
| `antigravity-1.5.20.txt` | Antigravity 1.5.20 | stdout of `agy models` |

## What comes from real output

Only these format details do. They come from live lookups on November 29, 2026, on macOS
26.3.1 arm64. No lookup sent a prompt. In the last round, all five lists passed the same
format checks as these samples (`known-format: yes`). Those checks need only the fields
listed under *Not confirmed*. Any other known field must have the type shown here, unless
it's missing or `null`. Which other fields are present, and when they're missing, comes from earlier
rounds. [Results and limits](../../../docs/agent-launch-validation.md)

- **JSON:** the key names and value types. Other keys can be present and are ignored. The
  layout and the order of keys are made up.
- **Claude:** `type` is `control_response`, `response.subtype` is `success`, and
  `response.response.models` is a list. In each model, `value`, `resolvedModel`,
  `displayName` and `description` are text, `supportsEffort` is true or false, and
  `supportedEffortLevels` is a list of text. Both effort fields can be missing.
- **Codex:** each page has a `data` list. `nextCursor` is text, except on the last page,
  where it is `null`. In each model, `id`, `model`, `displayName`, `description` and
  `defaultReasoningEffort` are text, and `hidden` and `isDefault` are true or false. Each
  item in `supportedReasoningEfforts` has `reasoningEffort` and `description` text.
- **All three text lists:** every line ends with one newline, including the last.
- **OpenCode:** each line is `provider/model`.
- **Pi:** the first line is the header `provider`, `model`, `context`, `max-out`,
  `thinking`, `images`. Each column is padded with spaces to its widest cell, and columns
  are joined by two spaces. The last column is padded too, so lines can end with spaces.
  `context` and `max-out` are numbers, with an optional decimal part and an optional `K`
  or `M`. `thinking` and `images` are `yes` or `no`.
- **Antigravity:** each line is a model, one tab and a label. There is no header.

## Not confirmed

A value made up for these samples says nothing about these:

- Which other JSON fields can be missing or `null`. The format checks need only Claude's
  `value`, Codex's `model`, and `reasoningEffort` in each Codex effort.
- Which effort words real lists use. The checks accept any text.
- Whether Codex's `id` and `model` can differ. They differ here so that a test shows which
  one a parser reads. The [thread test](../../../docs/agent-launch-validation.md#codex-threads)
  used `model`.
- Whether an OpenCode model name can contain another `/`. One here does, so that a test
  shows whether a parser splits at the first one. It doesn't show what a real list
  contains.
- Whether OpenCode's IDs can contain spaces. The live check allows them, so its
  `known-format: yes` doesn't show that there are none. The parser doesn't allow them, so
  one would make the whole list unreadable.
- How any list looks on Windows. OpenCode 2.4.2's code ends each line with Node's `EOL`,
  which is `\r\n` there, so the parser accepts that too. It hasn't been run there.
- What OpenCode prints if it has no models. Its 2.4.2 code prints nothing, and no live test
  has shown it.
- Whether OpenCode's list can have a header. The checks don't expect one.
- Whether lists can contain escape codes. The checks refuse them.

## Pi's message when there are no models

The samples don't include this, because the live lookups found models. Pi 1.7.0's own source
(`formatNoModelsAvailableMessage`) prints `No models available.` and sign-in help to stdout,
and then exits with 0. No live test has shown it. Its source also pads each cell with
JavaScript's `padEnd`, which counts UTF-16 units. The unit tests have made-up versions of
both.

## What uses the samples

- `src/probe/models/tests.rs` and `src/codex/model_list_tests.rs` read them, and broken
  versions of them.
- The fake agent answers with them in `tests/claude_adapter/models.rs`,
  `tests/codex_adapter/models.rs` and `tests/probe_agents/models.rs`.

## Checks

A live lookup test only checks whether the whole output fits its format, then prints
`known-format: yes` or `known-format: no`. **It can't save anything from a list**, and it
never reads these files. The offline test
`saved_model_samples_are_made_up_and_fit_their_formats` checks that every sample fits the
same format and that its names are made up. If a format changes, write new made-up values.
**Never copy or change real ones.**
