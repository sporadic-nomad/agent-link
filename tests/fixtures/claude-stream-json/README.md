Synthetic protocol projections, not recorded CLI output. Pinned evidence: Claude
Agent SDK Python 0.2.182, commit 4720d367f7db9d5df8a166c74d7f36a538ac8c34,
`_internal/query.py`, `_internal/message_parser.py`, and `types.py`; bundled CLI
pin 2.1.325. No authenticated model or proprietary CLI was run. Shared Rust fake-agent
peer exercises persistent stdin, exact request correlation and delayed EOF.

The peer's `resume-` scenes don't use these files, and all their frames are made up. Only
the order in `resume-after-input` comes from
[a live check](../../../docs/agent-launch-validation.md#claude-sessions), of 2.1.332 with
`--safe-mode`. The order in every other scene is made up too.
