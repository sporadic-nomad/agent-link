#!/usr/bin/env python3
"""Run the same non-live validation on developer machines and CI."""

import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def run(*args, env=None):
    print("+ " + " ".join(args), flush=True)
    subprocess.run(args, check=True, env=env)


def run_tests():
    command = ("cargo", "test", "--locked", "--workspace", "--all-features", "--no-fail-fast", "--", "--test-threads=1")
    if sys.platform != "linux" or os.environ.get("TMPDIR"):
        run(*command)
        return
    # Model lookups never use a folder that other users can change, such as Linux's usual
    # `/tmp`. Only this user can open this one. The home folder must be safe too.
    with tempfile.TemporaryDirectory(prefix="agent-link-tests-", dir=Path.home()) as folder:
        run(*command, env={**os.environ, "TMPDIR": folder})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--skip-tests", action="store_true", help="Only run static checks")
    args = parser.parse_args()
    os.chdir(Path(__file__).resolve().parent.parent)
    run(sys.executable, "scripts/check_docs.py")
    run("cargo", "fmt", "--all", "--", "--check")
    for features in ("", "screen", "observers", "transcript", "turns", "turns,tokio", "questions", "questions,tokio", "approvals", "approvals,codex", "approvals,acp", "approvals,claude", "agent", "tools", "tools,rpc", "tools,codex", "tools,acp", "tools,claude", "tools,pi", "tools,tokio", "rpc", "acp", "codex", "claude", "pi", "probe", "probe-models", "serde", "agent,serde", "probe,serde", "probe-models,serde", "tokio", "agent,tokio", "rpc,probe,tokio", "codex,tokio", "acp,tokio", "claude,tokio", "pi,tokio", "session", "session,tokio", "session,approvals", "session,tools"):
        command = ["cargo", "clippy", "--locked", "--lib", "--no-default-features"]
        if features:
            command += ["--features", features]
        run(*command, "--", "-D", "warnings")
    # On its own, so it can't rely on `agent-link` features that other packages turn on.
    run("cargo", "clippy", "--locked", "-p", "agent-link-config", "--all-targets", "--no-default-features", "--", "-D", "warnings")
    run("cargo", "clippy", "--locked", "-p", "agent-link-config", "--all-targets", "--features", "keychain", "--", "-D", "warnings")
    run("cargo", "package", "--locked", "--list", "--allow-dirty", "-p", "agent-link-config")
    run("cargo", "clippy", "--locked", "-p", "agent-link-supervisor", "--lib", "--no-default-features", "--", "-D", "warnings")
    run("cargo", "clippy", "--locked", "-p", "agent-link-supervisor", "--lib", "--no-default-features", "--features", "codex", "--", "-D", "warnings")
    run("cargo", "clippy", "--locked", "-p", "agent-link-daemon", "--all-targets", "--no-default-features", "--", "-D", "warnings")

    run("cargo", "clippy", "--locked", "-p", "agent-link-http", "--lib", "--no-default-features", "--", "-D", "warnings")
    run("cargo", "clippy", "--locked", "--workspace", "--all-features", "--all-targets", "--", "-D", "warnings")
    env = os.environ.copy()
    env["RUSTDOCFLAGS"] = (env.get("RUSTDOCFLAGS", "") + " -D warnings").strip()
    run("cargo", "doc", "--locked", "-p", "agent-link", "--no-deps", env=env)
    run("cargo", "doc", "--locked", "-p", "agent-link", "--no-deps", "--no-default-features", "--features", "turns", env=env)
    # Without `tokio`: links to its optional methods must not break the build.
    run("cargo", "doc", "--locked", "-p", "agent-link", "--no-deps", "--features", "session", env=env)
    run("cargo", "doc", "--locked", "--workspace", "--no-deps", "--all-features", env=env)
    if not args.skip_tests:
        run("cargo", "test", "--locked", "-p", "agent-link-config", "--no-default-features", "--test", "secrets", "--", "--test-threads=1")
        run_tests()


if __name__ == "__main__":
    main()
