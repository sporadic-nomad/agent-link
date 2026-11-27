#!/usr/bin/env python3
"""Check Antigravity 1.5.17 with a scripted loopback peer on macOS arm64."""

import argparse
from contextlib import closing
import errno
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import select
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time


class GeminiPeer(BaseHTTPRequestHandler):
    """One fixed Gemini response. Reject unrelated calls and bound input."""

    def setup(self):
        super().setup()
        self.connection.settimeout(5)

    def log_message(self, *_args):
        pass

    def do_POST(self):
        path = self.path.split("?", 1)[0]
        if not path.endswith((":streamGenerateContent", ":generateContent")):
            self.send_error(404)
            return
        size = int(self.headers.get("Content-Length", "0"))
        if not 0 < size <= 1024 * 1024:
            self.send_error(413)
            return
        request = json.loads(self.rfile.read(size))
        if not any(
            "Reply with PONG." in (part.get("text") or "")
            for entry in request.get("contents", [])
            for part in entry.get("parts", [])
        ):
            self.send_error(400, "Unexpected prompt")
            return

        reply = json.dumps(
            {
                "candidates": [{
                    "content": {"role": "model", "parts": [{"text": "PONG"}]},
                    "finishReason": "STOP",
                    "index": 0,
                }],
                "usageMetadata": {
                    "promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2
                },
            }
        )
        if path.endswith(":streamGenerateContent"):
            self.respond("text/event-stream", f"data: {reply}\n\n")
        else:
            self.respond("application/json", reply)

    def respond(self, content_type, body):
        payload = body.encode()
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


TEST_NAME = "antigravity_local_peer"
CLEANUP_SECONDS = 5
POLL_SECONDS = 0.1
cancel_signal = None


class Cancelled(Exception):
    pass


def request_cancel(signum, _frame):
    # Defer unwinding until subprocesses and authorized watchers are tracked.
    global cancel_signal
    if cancel_signal is None:
        cancel_signal = signal.Signals(signum)


def check_cancel():
    if cancel_signal is not None:
        raise Cancelled


def next_event(queue, deadline):
    while True:
        check_cancel()
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return None
        events = queue.control(None, 1, min(remaining, POLL_SECONDS))
        if events:
            check_cancel()
            return events[0]


def stop_group(process):
    # The caller still owns the unreaped group leader, so its ID cannot be reused.
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        # Darwin can report EPERM for a group with only an exited leader.
        # A bounded wait still requires the leader to have exited.
        pass
    return process.wait(timeout=CLEANUP_SECONDS)


def watch_exit(queue, process):
    watch = select.kevent(
        process.pid, filter=select.KQ_FILTER_PROC,
        flags=select.KQ_EV_ADD | select.KQ_EV_ONESHOT, fflags=select.KQ_NOTE_EXIT,
    )
    try:
        queue.control([watch], 0)
    except ProcessLookupError:
        return False  # The child exited before registration and is still unreaped.
    return True


def build_test(repo):
    command = [
        "cargo", "test", "--locked", "--features", "acp,probe",
        "--test", "antigravity_live", "--no-run", "--message-format=json",
    ]
    # A file avoids waiting for stdout EOF from an inherited descriptor.
    with tempfile.TemporaryFile(mode="w+") as messages:
        with closing(select.kqueue()) as queue:
            check_cancel()
            cargo = subprocess.Popen(
                command, cwd=repo, stdout=messages, start_new_session=True,
            )
            try:
                if (watch_exit(queue, cargo)
                        and next_event(queue, time.monotonic() + 180) is None):
                    raise subprocess.TimeoutExpired(command, 180)
            finally:
                status = stop_group(cargo)
        check_cancel()
        messages.seek(0)
        executables = []
        for line in messages:
            try:
                message = json.loads(line)
            except ValueError:
                continue
            if message.get("reason") == "compiler-message":
                print(message["message"]["rendered"] or "", end="", file=sys.stderr)
            if (message.get("reason") == "compiler-artifact"
                    and message["target"]["name"] == "antigravity_live"
                    and message["profile"]["test"] and message.get("executable")):
                executables.append(message["executable"])
    if status:
        raise subprocess.CalledProcessError(status, command)
    if len(executables) != 1:
        raise RuntimeError("Cargo did not identify a unique Antigravity smoke test executable")
    return executables[0]


def watch_agy(control, command):
    # Keep a watcher outside the group killed by agent-link, but run agy inside that
    # group so it keeps the original session and controlling terminal.
    group = os.getpgrp()
    watcher = os.fork()
    if watcher:
        _, status = os.waitpid(watcher, 0)
        return os.waitstatus_to_exitcode(status)
    os.setpgid(0, 0)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as owner:
        owner.settimeout(CLEANUP_SECONDS)
        owner.connect(control)
        if owner.recv(1) != b"+":
            return 1
        agy = subprocess.Popen(command, preexec_fn=lambda: os.setpgid(0, group))
        # Only agy should hold the test's streams if the shim is killed.
        for fd in (0, 1, 2):
            os.close(fd)
        forced = False
        try:
            owner.settimeout(0.1)
            while agy.poll() is None:
                try:
                    if not owner.recv(1):
                        break
                except socket.timeout:
                    continue
        finally:
            if agy.returncode is None:
                # The watcher is the only waiter for this direct child.
                agy.kill()
                agy.wait(timeout=CLEANUP_SECONDS)
                forced = True
            try:
                owner.sendall(b"K" if forced else b"D")
            except BrokenPipeError:
                pass  # The outer runner can also disappear.
        return agy.returncode


def finish_watches(listener, watches):
    # No unregistered watcher can start agy. Registered watchers stop and
    # reap their own children before the peer or isolated files go away.
    listener.close()
    deadline = time.monotonic() + CLEANUP_SECONDS
    results = []
    try:
        for conn in watches:
            try:
                conn.shutdown(socket.SHUT_WR)
            except OSError as error:
                if error.errno != errno.ENOTCONN:
                    raise
        for conn in watches:
            conn.settimeout(max(0.01, deadline - time.monotonic()))
            results.append(conn.recv(1))
    finally:
        for conn in watches:
            conn.close()
    if any(result not in (b"K", b"D") for result in results):
        raise RuntimeError("An Antigravity watcher failed to confirm child cleanup")
    return results


def run_test(executable, repo, env, listener, inject_hang):
    command = [
        executable, TEST_NAME, "--ignored", "--exact", "--test-threads=1",
    ]
    timeout = 20 if inject_hang else 150
    deadline = time.monotonic() + timeout
    watches = []
    timed_out = False
    with closing(select.kqueue()) as queue:
        listener.setblocking(False)
        accept = select.kevent(
            listener.fileno(), filter=select.KQ_FILTER_READ, flags=select.KQ_EV_ADD,
        )
        queue.control([accept], 0)
        check_cancel()
        test = subprocess.Popen(command, cwd=repo, env=env, start_new_session=True)
        try:
            if watch_exit(queue, test):
                while True:
                    event = next_event(queue, deadline)
                    if event is None:
                        timed_out = True
                        break
                    if event.filter == select.KQ_FILTER_PROC:
                        break
                    try:
                        conn, _ = listener.accept()
                    except BlockingIOError:
                        continue
                    # Own the connection before permitting this watcher to launch agy.
                    watches.append(conn)
                    conn.settimeout(min(CLEANUP_SECONDS, max(0.01, deadline - time.monotonic())))
                    try:
                        conn.sendall(b"+")
                    except (BrokenPipeError, ConnectionResetError):
                        watches.pop()
                        conn.close()
        finally:
            try:
                stop_group(test)
            finally:
                results = finish_watches(listener, watches)
    check_cancel()
    if inject_hang:
        marker = Path(env["AGENT_LINK_AGY_SMOKE_ROOT"]) / "hang-ready"
        if not timed_out or not marker.is_file() or b"K" not in results:
            raise RuntimeError("The injected hang did not exercise active CLI cleanup")
    elif timed_out:
        raise subprocess.TimeoutExpired(command, timeout)
    elif test.returncode:
        raise subprocess.CalledProcessError(test.returncode, command)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agy", default=shutil.which("agy"), help="path to agy 1.5.17")
    parser.add_argument("--inject-hang", action="store_true",
                        help="verify cleanup after a hung test is killed")
    args = parser.parse_args()
    sandbox = Path("/usr/bin/sandbox-exec")
    if (platform.system(), platform.machine()) != ("Darwin", "arm64") or not sandbox.is_file():
        parser.error("requires macOS arm64 with sandbox-exec")
    if not args.agy:
        parser.error("agy not found")
    binary = Path(args.agy).resolve(strict=True)

    repo = Path(__file__).resolve().parents[1]
    executable = build_test(repo)

    with tempfile.TemporaryDirectory(prefix="agent-link-agy-", dir="/private/tmp") as temp:
        root = Path(temp).resolve()
        with (ThreadingHTTPServer(("127.0.0.1", 0), GeminiPeer) as peer,
              socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener):
            control = root / "watch.sock"
            listener.bind(str(control))
            listener.listen()
            host, port = peer.server_address
            for home in ("authenticated", "interactive"):
                config = root / home / ".gemini" / "antigravity-cli"
                config.mkdir(parents=True)
                (config / "settings.json").write_text('{"modelProvider":"gemini"}\n')
            for name in ("signed-out", "workspace"):
                (root / name).mkdir()
            real_home = json.dumps(str(Path.home().resolve()))
            policy = (
                "(version 1)(allow default)"
                "(deny process-fork)"
                "(deny network-outbound)"
                f'(allow network-outbound (remote ip "localhost:{port}"))'
                f"(deny file-read* (subpath {real_home}))"
                f"(allow file-read* (literal {json.dumps(str(binary))}))"
                "(deny file-write*)"
                f"(allow file-write* (subpath {json.dumps(str(root))})"
                ' (literal "/dev/null"))'
            )
            shim = root / "agy"
            shim.write_text(
                "#!/bin/sh\nexec "
                + shlex.join([
                    sys.executable, "-I", str(Path(__file__).resolve()), "--watch-agy",
                    str(control), str(sandbox), "-p", policy, str(binary),
                ])
                + ' "$@"\n'
            )
            shim.chmod(0o700)
            thread = threading.Thread(target=peer.serve_forever, daemon=True)
            thread.start()
            try:
                env = dict(os.environ)
                env["AGENT_LINK_AGY_SMOKE_ROOT"] = str(root)
                env["AGENT_LINK_AGY_SMOKE_URL"] = f"http://{host}:{port}"
                env.pop("AGENT_LINK_AGY_INJECT_HANG", None)
                if args.inject_hang:
                    env["AGENT_LINK_AGY_INJECT_HANG"] = "1"
                run_test(executable, repo, env, listener, args.inject_hang)
            finally:
                peer.shutdown()
                thread.join()
    if args.inject_hang:
        if root.exists():
            raise RuntimeError("The injected hang left the temporary directory behind")
        print("Injected hang verified: the test and CLI children exited and the temporary directory was removed")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--watch-agy"]:
        # Both fork branches exit without flushing any inherited Python streams.
        os._exit(watch_agy(sys.argv[2], sys.argv[3:]) & 0xff)
    for signum in (signal.SIGTERM, signal.SIGINT):
        signal.signal(signum, request_cancel)
    try:
        main()
        check_cancel()
    except Cancelled:
        print(f"Antigravity smoke cancelled by {cancel_signal.name}", file=sys.stderr)
        sys.exit(128 + cancel_signal)
