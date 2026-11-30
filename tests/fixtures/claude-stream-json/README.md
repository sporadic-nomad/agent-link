Synthetic protocol projections, not recorded CLI output. Pinned evidence: Claude
Agent SDK Python 0.2.182, commit 4720d367f7db9d5df8a166c74d7f36a538ac8c34,
`_internal/query.py`, `_internal/message_parser.py`, and `types.py`; bundled CLI
pin 2.1.325. No authenticated model or proprietary CLI was run. Shared Rust fake-agent
peer exercises persistent stdin, exact request correlation and delayed EOF.

The peer's `resume-` scenes don't use these files. Their frames are made up, and only their
order comes from [a live check of 2.1.332](../../../docs/agent-launch-validation.md#claude-sessions).
