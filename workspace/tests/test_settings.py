"""`.env` is the one place for settings. Jammy and llm read it whole (`env_file`); the workspace and firewall get a short
list in the compose files instead, so the agent's shell never holds your provider key or password. These checks catch
a setting that reaches no container, and a secret that reaches the workspace."""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
COMPOSE_FILES = ["docker-compose.yml", "docker-compose.camofox.yml", "docker-compose.privacy.yml"]
# Never in the workspace or firewall: the shell has sudo and can read their environment.
SECRETS = {"LLM_API_KEY", "LITELLM_MASTER_KEY", "JAMMY_PASSWORD", "DISCORD_TOKEN", "JAMMY_UPDATER_TOKEN", "SEARXNG_SECRET", "RUNNER_TOKEN"}
SANDBOX = ("workspace", "firewall")
# Read by Docker Compose itself, not by a container.
COMPOSE_SETTINGS = {"COMPOSE_FILE"}


def example_names() -> set[str]:
    text = (ROOT / ".env.example").read_text()
    return set(re.findall(r"^#?\s*([A-Z][A-Z0-9_]*)=", text, re.M))


def literals(pattern: str, skip: tuple[str, ...] = ()) -> set[str]:
    names = set()
    for path in ROOT.glob(pattern):
        if path.name in skip:
            continue
        names |= set(re.findall(r"\"([A-Z][A-Z0-9_]+)\"", path.read_text()))
    return names


def services() -> dict[str, list[dict]]:
    """Each service's `env_file` and `environment` across the compose files, in order. The compose files are plain
    two-space YAML, and the workspace image has no YAML parser, so this reads just those two keys by indentation."""
    found: dict[str, list[dict]] = {}
    for name in COMPOSE_FILES:
        spec = section = None
        top = ""
        for line in (ROOT / name).read_text().splitlines():
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            indent = len(line) - len(line.lstrip())
            if indent == 0:
                top = line.strip()
            elif indent == 2 and top == "services:":
                spec = {}
                found.setdefault(line.strip().rstrip(":"), []).append(spec)
            elif indent == 4 and spec is not None and top == "services:":
                key, _, value = line.strip().partition(":")
                section = key
                if key == "env_file":
                    spec["env_file"] = value.strip()
                elif key == "environment":
                    spec["environment"] = {}
            elif indent == 6 and section == "environment" and spec is not None:
                key, _, value = line.strip().partition(":")
                spec["environment"][key] = value.strip()
    return found


def environment(specs: list[dict]) -> dict[str, str]:
    merged: dict[str, str] = {}
    for spec in specs:
        merged.update(spec.get("environment", {}))
    return merged


def env_files(specs: list[dict]) -> list:
    return [spec["env_file"] for spec in specs if "env_file" in spec]


class SettingsTests(unittest.TestCase):
    def test_jammy_and_llm_read_all_of_env(self):
        found = services()
        for service in ("jammy", "llm"):
            self.assertIn(".env", env_files(found[service]), service)

    def test_sandbox_gets_no_env_file_and_no_secrets(self):
        found = services()
        for service in SANDBOX:
            self.assertEqual(env_files(found[service]), [], service)
            env = environment(found[service])
            for key, value in env.items():
                self.assertNotIn(key, SECRETS, f"{service} gets {key}")
                for secret in SECRETS:
                    self.assertNotIn("${" + secret, value, f"{service} gets {secret} as {key}")

    def test_the_runner_gets_its_token_and_nothing_else_secret(self):
        env = environment(services()["runner"])
        self.assertEqual(env_files(services()["runner"]), [])
        self.assertEqual({k for k, v in env.items() if any("${" + s in v for s in SECRETS)}, {"RUNNER_TOKEN"})
        self.assertNotIn("WORKSPACE_TOKEN", "".join(env.values()))

    def test_every_compose_variable_is_in_env_example(self):
        used = set()
        for name in COMPOSE_FILES:
            used |= set(re.findall(r"\$\{([A-Z][A-Z0-9_]*)", (ROOT / name).read_text()))
        self.assertEqual(used - example_names(), set(), "add these to .env.example")

    def test_workspace_settings_are_passed_to_the_workspace(self):
        """A setting the sidecar reads is only seen if the workspace or firewall service lists it."""
        found = services()
        passed = set(environment(found["workspace"])) | set(environment(found["firewall"]))
        # runner.py runs in the runner container, which gets its own short list.
        read = literals("workspace/sidecar/*.py", skip=("runner.py",)) & example_names()
        self.assertEqual(read - passed, set(), "list these under the workspace's environment in docker-compose.yml")

    def test_every_setting_reaches_something(self):
        compose = "".join((ROOT / name).read_text() for name in COMPOSE_FILES)
        litellm = set(re.findall(r"os\.environ/([A-Z][A-Z0-9_]*)", (ROOT / "litellm/config.yaml").read_text()))
        read = literals("server/src/**/*.rs") | literals("workspace/sidecar/*.py") | litellm
        unused = {name for name in example_names() - read - COMPOSE_SETTINGS if "${" + name not in compose}
        self.assertEqual(unused, set(), "nothing reads these .env.example settings")


if __name__ == "__main__":
    unittest.main()
