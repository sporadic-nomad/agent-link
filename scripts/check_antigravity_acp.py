#!/usr/bin/env python3
"""Check Antigravity 1.5.17 with a scripted loopback peer on macOS arm64."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import shlex
import shutil
import subprocess
import tempfile
import threading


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agy", default=shutil.which("agy"), help="path to agy 1.5.17")
    args = parser.parse_args()
    sandbox = Path("/usr/bin/sandbox-exec")
    if (platform.system(), platform.machine()) != ("Darwin", "arm64") or not sandbox.is_file():
        parser.error("requires macOS arm64 with sandbox-exec")
    if not args.agy:
        parser.error("agy not found")
    binary = Path(args.agy).resolve(strict=True)

    repo = Path(__file__).resolve().parents[1]
    command = [
        "cargo", "test", "--locked", "--features", "acp,probe",
        "--test", "antigravity_live", "antigravity_local_peer",
    ]
    subprocess.run([*command, "--no-run"], cwd=repo, check=True, timeout=180)

    with tempfile.TemporaryDirectory(prefix="agent-link-agy-", dir="/private/tmp") as temp:
        root = Path(temp).resolve()
        with ThreadingHTTPServer(("127.0.0.1", 0), GeminiPeer) as peer:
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
                + shlex.join([str(sandbox), "-p", policy, str(binary)])
                + ' "$@"\n'
            )
            shim.chmod(0o700)
            thread = threading.Thread(target=peer.serve_forever, daemon=True)
            thread.start()
            try:
                env = dict(os.environ)
                env["AGENT_LINK_AGY_SMOKE_ROOT"] = str(root)
                env["AGENT_LINK_AGY_SMOKE_URL"] = f"http://{host}:{port}"
                subprocess.run(
                    [*command, "--", "--ignored", "--exact", "--test-threads=1"],
                    cwd=repo, env=env, check=True, timeout=150,
                )
            finally:
                peer.shutdown()
                thread.join()


if __name__ == "__main__":
    main()
