"""scripts/jammy-updater.py with Docker and git faked: what an update changes, and what it puts back."""

import importlib.util
import subprocess
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "jammy-updater.py"
spec = importlib.util.spec_from_file_location("jammy_updater", SCRIPT)
updater = importlib.util.module_from_spec(spec)
spec.loader.exec_module(updater)


class FakeStack:
    def __init__(self, host):
        self.host, self.files = host, ["/srv/jammy/docker-compose.yml", "/srv/jammy/docker-compose.privacy.yml"]

    def running(self):
        return dict(self.host.running)

    def jammy_environment(self):
        return {}

    def config(self):
        return {name: {"image": f"ghcr.io/x/{name}:latest"} for name in self.host.running}

    def compose(self, *args, **kwargs):
        self.host.calls.append(("compose", *args))
        if args[0] == "pull":
            self.host.local.update(self.host.published)
        if args[0] == "up" and "--pull" not in args and self.host.broken:
            raise subprocess.CalledProcessError(1, ["docker", "compose", "up"])
        if args[0] == "up":
            self.host.running = {name: self.host.local[f"ghcr.io/x/{name}:latest"] for name in self.host.running}


class Host:
    """The Docker host and checkout the fakes act on."""

    def __init__(self, published=None, head="c1", target="c1", edited=(), broken=False):
        self.running = {"jammy": "old-j", "workspace": "old-w"}
        self.local = {"ghcr.io/x/jammy:latest": "old-j", "ghcr.io/x/workspace:latest": "old-w"}
        self.published = published or {}
        self.head, self.target, self.edited, self.broken = head, target, list(edited), broken
        self.calls = []

    def docker(self, *args, **kwargs):
        self.calls.append(("docker", *args))
        if args[:2] == ("image", "tag"):
            self.local[args[3]] = self.local.get(args[2], args[2])
        if args[0] == "pull":
            self.local["ghcr.io/x/jammy:latest"] = self.published.get("ghcr.io/x/jammy:latest", "old-j")
        return ""

    def git(self, *args, **kwargs):
        self.calls.append(("git", *args))
        if args[0] == "rev-parse":
            return self.head + "\n"
        if args[0] == "status":
            return "".join(f" M {name}\n" for name in self.edited)
        if args[0] == "merge" or args[0] == "reset":
            self.head = args[-1]
        return ""


class UpdateTest(unittest.TestCase):
    def update(self, host):
        saved = {name: getattr(updater, name) for name in ("docker", "git", "checkout", "image_id", "revision", "IMAGE")}
        updater.IMAGE = "ghcr.io/x/jammy:latest"
        updater.docker, updater.git, updater.checkout = host.docker, host.git, lambda: True
        updater.image_id = lambda reference: host.local[reference]
        updater.revision = lambda reference: host.target
        try:
            job = updater.Update(FakeStack(host))
            job.script_changed = lambda head, moved: False
            job.run()
            return job.status()
        finally:
            for name, value in saved.items():
                setattr(updater, name, value)

    def test_nothing_new_changes_nothing(self):
        host = Host()
        self.assertEqual(self.update(host)["state"], "current")
        self.assertFalse([call for call in host.calls if call[:2] == ("compose", "up")])

    def test_a_new_build_moves_the_files_and_recreates_what_changed(self):
        host = Host(published={"ghcr.io/x/jammy:latest": "new-j", "ghcr.io/x/workspace:latest": "new-w"}, target="c2")
        result = self.update(host)
        self.assertEqual((result["state"], result["services"]), ("updated", ["jammy", "workspace"]))
        self.assertEqual(host.head, "c2")
        self.assertEqual(host.running, {"jammy": "new-j", "workspace": "new-w"})

    def test_local_edits_stop_the_update_before_anything_changes(self):
        host = Host(published={"ghcr.io/x/jammy:latest": "new-j"}, target="c2", edited=["docker-compose.yml"])
        result = self.update(host)
        self.assertEqual(result["state"], "edited")
        self.assertIn("docker-compose.yml", result["detail"])
        self.assertIn("docker-compose.override.yml", result["detail"])
        self.assertEqual((host.head, host.running["jammy"]), ("c1", "old-j"))

    def test_a_broken_build_puts_back_the_previous_files_and_images(self):
        host = Host(published={"ghcr.io/x/jammy:latest": "new-j"}, target="c2", broken=True)
        result = self.update(host)
        self.assertEqual((result["state"], result["services"]), ("restored", ["jammy"]))
        self.assertEqual(host.head, "c1")
        self.assertEqual(host.running, {"jammy": "old-j", "workspace": "old-w"})

    def test_failures_are_one_short_line(self):
        error = subprocess.CalledProcessError(1, ["docker", "compose", "-f", "/srv/a.yml", "pull", "--policy", "always"])
        self.assertEqual(updater.describe(error), "docker compose pull failed (exit 1); see the updater's log.")


if __name__ == "__main__":
    unittest.main()
