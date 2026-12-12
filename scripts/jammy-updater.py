"""Jammy's host-side updater: brings the checkout's files and every container up to the newest published build.

Run it on the Docker host from the directory where you run Compose (docs/docker.md#updates). Jammy asks it to update
from Settings -> App updates, and by itself every 15 minutes while no reply is running (JAMMY_AUTO_UPDATE).

An update:
1. pulls the jammy image and reads the commit it was built from (its org.opencontainers.image.revision label);
2. if this directory is a git checkout, moves it to that commit with a fast-forward, so docker-compose.yml, the LiteLLM
   config and the firewall policy always match the images. Local edits to tracked files stop the update ("edited"):
   keep them in docker-compose.override.yml and .env, which git ignores;
3. pulls every service's image and recreates the services whose image or settings changed, with the same Compose
   files the running stack was started with, and waits for them to be healthy;
4. if that fails, puts back the previous commit and images and starts those again ("restored").
"""

import argparse
import hmac
import json
import os
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


IMAGE = "ghcr.io/aaronburt/jammy-next:latest"
REVISION_LABEL = "org.opencontainers.image.revision"
FILES_LABEL = "com.docker.compose.project.config_files"
SELF = Path(__file__).resolve()
# Each running service's image is tagged here before an update, so a rollback has it even after the pull replaced the
# tag it runs under (Docker's containerd image store deletes untagged images).
ROLLBACK = "jammy-rollback/{}:previous"
UPDATE_ERRORS = (OSError, ValueError, subprocess.SubprocessError)
PROGRESS = ("pulling", "restarting")


def run(program, *args, capture=False, timeout=15):
    return subprocess.run(
        [program, *args], check=True, timeout=timeout, text=True, encoding="utf-8",
        stdout=subprocess.PIPE if capture else None,
    ).stdout


def docker(*args, capture=False, timeout=15):
    return run("docker", *args, capture=capture, timeout=timeout)


def git(*args, capture=True, timeout=60):
    return run("git", *args, capture=capture, timeout=timeout)


class Stack:
    """The Compose project in the current directory, addressed with the files it was last started with, so an update
    never drops an overlay (privacy, camofox, an override) that a plain `docker compose` would leave out."""

    def __init__(self):
        self.files = []

    def compose(self, *args, capture=False, timeout=15):
        flags = [part for path in self.files for part in ("-f", path)]
        return docker("compose", *flags, *args, capture=capture, timeout=timeout)

    def config(self):
        return json.loads(self.compose("config", "--format", "json", capture=True)).get("services", {})

    def jammy_environment(self):
        service = self.config().get("jammy", {})
        if service.get("image") != IMAGE or "build" in service:
            raise ValueError(f"The jammy service must use {IMAGE}")
        return service.get("environment", {})

    def running(self):
        """{service: image id} of the running containers, after adopting the Compose files they were started with."""
        self.files = []
        ids = self.compose("ps", "--status", "running", "-q", capture=True).split()
        found = {}
        for container in ids:
            line = docker("inspect", "--format",
                          '{{index .Config.Labels "com.docker.compose.service"}} {{.Image}} '
                          '{{index .Config.Labels "' + FILES_LABEL + '"}}', container, capture=True).strip()
            service, image, files = (line.split(" ", 2) + ["", ""])[:3]
            found[service] = image
            if service == "jammy" and files:
                self.files = files.split(",")
        if "jammy" not in found:
            raise ValueError("Expected a running jammy service in this Compose project")
        missing = [path for path in self.files if not Path(path).is_file()]
        if missing:
            raise ValueError(f"Jammy was started with Compose files that are gone: {', '.join(missing)}")
        return found


def image_id(reference):
    return docker("image", "inspect", "--format", "{{.Id}}", reference, capture=True).strip()


def revision(reference):
    return docker("image", "inspect", "--format", '{{index .Config.Labels "' + REVISION_LABEL + '"}}',
                  reference, capture=True).strip()


def checkout():
    """True when this directory is a git checkout whose files the updater should keep in step with the images."""
    try:
        return git("rev-parse", "--is-inside-work-tree").strip() == "true"
    except UPDATE_ERRORS:
        return False


def edited_files():
    return [line[3:] for line in git("status", "--porcelain", "--untracked-files=no").splitlines() if line.strip()]


def describe(error):
    """A short line for the page: which command failed, not its whole argument list."""
    if isinstance(error, subprocess.CalledProcessError):
        command = [part for part in error.cmd if not part.startswith(("-", "/"))]
        return f"{' '.join(command[:3])} failed (exit {error.returncode}); see the updater's log."
    if isinstance(error, subprocess.TimeoutExpired):
        return f"{' '.join(error.cmd[:3])} took too long; see the updater's log."
    return str(error)[:300]


class Blocked(Exception):
    """The update can't start for a reason the person must fix; nothing was changed."""


class Update:
    def __init__(self, stack=None):
        self.lock = threading.Lock()
        self.stack = stack or Stack()
        self.result = {"state": "idle", "services": [], "detail": ""}
        self.restart_self = False

    def status(self):
        with self.lock:
            return dict(self.result)

    def start(self):
        with self.lock:
            if self.result["state"] not in PROGRESS:
                self.result = {"state": "pulling", "services": [], "detail": ""}
                threading.Thread(target=self.run, daemon=True).start()
            return dict(self.result)

    def set(self, state, services=None, detail=""):
        with self.lock:
            self.result = {"state": state, "services": services or [], "detail": detail}

    def run(self):
        try:
            self.set(*self.install())
        except Blocked as error:
            print(f"Jammy update stopped: {error}", file=sys.stderr, flush=True)
            self.set("edited", detail=str(error))
        except UPDATE_ERRORS as error:
            print(f"Jammy update failed: {error}", file=sys.stderr, flush=True)
            self.set("failed", detail=describe(error))
        if self.restart_self:
            # The update brought a new version of this script: run it once the page has had time to read the result.
            threading.Timer(15, lambda: os.execv(sys.executable, [sys.executable, str(SELF), *sys.argv[1:]])).start()

    def install(self):
        stack = self.stack
        before = stack.running()
        stack.jammy_environment()
        references = {name: service.get("image") for name, service in stack.config().items() if service.get("image")}

        for name, image in before.items():
            docker("image", "tag", image, ROLLBACK.format(name))
        docker("pull", IMAGE, timeout=300)
        head = moved = None
        if checkout():
            head = git("rev-parse", "HEAD").strip()
            target = revision(IMAGE)
            if target and target != head:
                moved = self.fast_forward(head, target)
        if moved:
            references.update({name: service.get("image") for name, service in stack.config().items()
                               if service.get("image")})
        stack.compose("pull", "--policy", "always", "--ignore-buildable", timeout=600)

        changed = sorted(name for name, image in before.items()
                         if name in references and image_id(references[name]) != image)
        if not changed and not moved:
            return "current", [], ""

        self.set("restarting", changed)
        try:
            stack.compose("up", "-d", "--remove-orphans", "--wait", "--wait-timeout", "300", timeout=420)
        except UPDATE_ERRORS as error:
            print(f"Jammy did not start after the update, restoring the previous version: {error}",
                  file=sys.stderr, flush=True)
            self.restore(before, head if moved else None)
            return "restored", changed, "A container didn't become healthy within 5 minutes; see the updater's log."
        if moved:
            self.restart_self = self.script_changed(head, moved)
        return "updated", changed or ["files"], ""

    def fast_forward(self, head, target):
        git("fetch", "--quiet", "origin", timeout=120)
        try:
            git("cat-file", "-e", f"{target}^{{commit}}")
        except subprocess.CalledProcessError:
            print(f"Jammy update: commit {target[:12]} isn't on origin; leaving the files as they are",
                  file=sys.stderr, flush=True)
            return None
        edited = edited_files()
        if edited:
            raise Blocked("Local edits to " + ", ".join(edited[:5]) + " stop the update. Move them to "
                          "docker-compose.override.yml or .env (docs/docker.md#local-changes).")
        try:
            git("merge-base", "--is-ancestor", head, target)
        except subprocess.CalledProcessError:
            raise Blocked("This checkout has commits that aren't on main, so it can't move to the new version. "
                          "Run git status in it.") from None
        git("merge", "--ff-only", "--quiet", target)
        return target

    def script_changed(self, head, moved):
        """True when the update brought a new version of this script, which then needs a restart."""
        if not SELF.is_relative_to(Path.cwd().resolve()):
            return False
        diff = subprocess.run(["git", "diff", "--quiet", head, moved, "--", str(SELF.relative_to(Path.cwd().resolve()))],
                              timeout=15, check=False)
        return diff.returncode == 1

    def restore(self, before, head):
        stack = self.stack
        if head:
            git("reset", "--keep", "--quiet", head)
        for name, service in stack.config().items():
            reference = service.get("image")
            if name in before and reference and image_id(reference) != before[name]:
                docker("image", "tag", ROLLBACK.format(name), reference)
        stack.compose("up", "-d", "--remove-orphans", "--pull", "never", "--wait", "--wait-timeout", "300",
                      timeout=420)


def main():
    parser = argparse.ArgumentParser(description="Run Jammy's updater on its Docker host.")
    parser.add_argument("--bind", required=True, help="Host address reachable from the Jammy container")
    parser.add_argument("--port", type=int, default=8765)
    args = parser.parse_args()
    update = Update()
    try:
        try:
            update.stack.running()
        except ValueError as error:
            print(f"Jammy updater: {error}; using the default Compose files for now", flush=True)
        token = update.stack.jammy_environment().get("JAMMY_UPDATER_TOKEN") or ""
        if len(token) < 32 or not token.isascii() or not token.isalnum():
            raise ValueError("Set JAMMY_UPDATER_TOKEN to a random alphanumeric token of at least 32 characters")
    except UPDATE_ERRORS as error:
        parser.exit(1, f"{error}\n")

    authorization = f"Bearer {token}".encode()

    class Handler(BaseHTTPRequestHandler):
        def setup(self):
            self.request.settimeout(5)
            super().setup()

        def do_GET(self):
            self.reply(update.status)

        def do_POST(self):
            self.reply(update.start)

        def reply(self, action):
            if self.path != "/update":
                self.send_error(404)
                return
            supplied = self.headers.get("Authorization", "").encode()
            if not hmac.compare_digest(supplied, authorization):
                self.send_error(401)
                return
            body = json.dumps(action()).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_request(self, code="-", size="-"):
            pass

    with HTTPServer((args.bind, args.port), Handler) as server:
        print(f"Jammy updater listening on {args.bind}:{args.port}, files {update.stack.files or 'default'}",
              flush=True)
        server.serve_forever()


if __name__ == "__main__":
    main()
