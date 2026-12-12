"""The runner container: runs a bash script with secrets as environment variables, for the Jammy server only.

The agent's workspace never holds a secret, because its shell has sudo and could read it. Instead the Jammy server
sends a script the user approved (or trusts), with the secrets it names, here: `POST /run` with `RUNNER_TOKEN`,
`{script, env, stdin, timeout}`. Each run gets a fresh empty folder, a minimal environment plus those secrets, and is
killed with its whole process group when its time is up. The answer is the exit status and the combined output, which
the server cleans of the secrets' values before the agent sees it. This container is on its own network with the
Jammy server, so the workspace can't reach it. Started with `python3 -I runner.py`; it uses only the standard library.
"""

import base64
import hmac
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = 9100
MAX_BODY = 256 * 1024
MAX_OUTPUT = 256 * 1024
MAX_TIMEOUT = 600
# Files a script leaves in $OUT_DIR come back with the answer (base64), for the agent to save or attach to its reply.
MAX_FILES = 10
MAX_FILE_BYTES = 20 * 1024 * 1024
MAX_FILES_BYTES = 25 * 1024 * 1024
SAFE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._ -]{0,119}")
NAME = re.compile(r"[A-Z_][A-Z0-9_]{0,63}")
BASE_ENV = {
    "PATH": "/opt/venv/bin:/usr/local/bin:/usr/bin:/bin",
    "LANG": "C.UTF-8",
}


def collect(out_dir: str) -> tuple[list[dict], list[str]]:
    """The regular files the script left directly in `out_dir`, base64, and notes on any that were left out."""
    files, skipped, total = [], [], 0
    for entry in sorted(os.scandir(out_dir), key=lambda e: e.name):
        if not entry.is_file(follow_symlinks=False):
            skipped.append(f"{entry.name} (not a plain file)")
            continue
        size = entry.stat(follow_symlinks=False).st_size
        if not SAFE_NAME.fullmatch(entry.name):
            skipped.append(f"{entry.name[:60]!r} (use a plain file name)")
        elif len(files) >= MAX_FILES:
            skipped.append(f"{entry.name} (at most {MAX_FILES} files)")
        elif size > MAX_FILE_BYTES or total + size > MAX_FILES_BYTES:
            skipped.append(f"{entry.name} (too big: 20 MB a file, 25 MB in all)")
        else:
            with open(entry.path, "rb") as handle:
                data = handle.read(MAX_FILE_BYTES + 1)
            total += len(data)
            files.append({"name": entry.name, "size": len(data), "data": base64.b64encode(data).decode()})
    return files, skipped


def run(script: str, env: dict[str, str], stdin: str = "", timeout: int = 60) -> dict:
    """Runs `script` with bash in a new empty folder and returns `{exit, output, truncated, timed_out, files, skipped}`.
    Files it writes directly in `$OUT_DIR` come back in `files`."""
    folder = tempfile.mkdtemp(prefix="jammy-run-")
    try:
        path = os.path.join(folder, "script.sh")
        with open(path, "w") as handle:
            handle.write(script)
        out_dir = os.path.join(folder, "out")
        os.mkdir(out_dir)
        child_env = {**BASE_ENV, "HOME": folder, "TMPDIR": folder, "TZ": os.environ.get("TZ", "UTC"), "OUT_DIR": out_dir, **env}
        process = subprocess.Popen(
            ["bash", path], cwd=folder, env=child_env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, start_new_session=True,
        )
        timed_out = False
        try:
            output, _ = process.communicate(stdin.encode(), timeout=timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            output, _ = process.communicate()
        truncated = len(output) > MAX_OUTPUT
        files, skipped = collect(out_dir)
        return {
            "exit": None if timed_out else process.returncode,
            "output": output[:MAX_OUTPUT].decode(errors="replace"),
            "truncated": truncated,
            "timed_out": timed_out,
            "files": files,
            "skipped": skipped,
        }
    finally:
        shutil.rmtree(folder, ignore_errors=True)


def parse(body: object) -> tuple[str, dict[str, str], str, int]:
    if not isinstance(body, dict):
        raise ValueError("the body must be a JSON object")
    script, env, stdin = body.get("script"), body.get("env") or {}, body.get("stdin") or ""
    if not isinstance(script, str) or not script.strip():
        raise ValueError("script must be bash")
    if not isinstance(env, dict) or not all(isinstance(k, str) and NAME.fullmatch(k) and k != "OUT_DIR" and isinstance(v, str) for k, v in env.items()):
        raise ValueError("env must map variable names to text")
    if not isinstance(stdin, str):
        raise ValueError("stdin must be text")
    timeout = body.get("timeout", 60)
    if not isinstance(timeout, int) or isinstance(timeout, bool):
        raise ValueError("timeout must be whole seconds")
    return script, env, stdin, max(1, min(timeout, MAX_TIMEOUT))


def handler(token: str):
    class Handler(BaseHTTPRequestHandler):
        def answer(self, status: int, payload: dict) -> None:
            data = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            if self.path == "/healthz":
                self.answer(200, {"ok": True})
            else:
                self.answer(404, {"error": "not found"})

        def do_POST(self):
            given = self.headers.get("Authorization", "")
            if not token or not hmac.compare_digest(given.encode(), f"Bearer {token}".encode()):
                self.answer(401, {"error": "unauthorised"})
                return
            if self.path != "/run":
                self.answer(404, {"error": "not found"})
                return
            length = int(self.headers.get("Content-Length") or 0)
            if length > MAX_BODY:
                self.answer(413, {"error": "the request is too large"})
                return
            try:
                script, env, stdin, timeout = parse(json.loads(self.rfile.read(length) or b"null"))
            except ValueError as error:
                self.answer(400, {"error": str(error)})
                return
            try:
                self.answer(200, run(script, env, stdin, timeout))
            except OSError as error:
                self.answer(500, {"error": f"the script couldn't start: {error}"})

        def log_message(self, *args):
            pass

    return Handler


def main() -> None:
    token = os.environ.pop("RUNNER_TOKEN", "").strip()
    if not token:
        print("jammy-runner: RUNNER_TOKEN is not set, so every run is refused (see docs/secrets.md)", file=sys.stderr)
    server = ThreadingHTTPServer(("0.0.0.0", PORT), handler(token))
    print(f"jammy-runner: listening on {PORT}", file=sys.stderr)
    server.serve_forever()


if __name__ == "__main__":
    main()
