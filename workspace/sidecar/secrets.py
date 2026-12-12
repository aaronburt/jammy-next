"""Secrets: the agent's scripts can use saved secrets without the agent ever reading them.

The Jammy server keeps each secret's value and sends this container only the names and notes (`secrets` in the reply
body), and the scripts the user trusts (`trusted_scripts`). `run_with_secrets` sends a bash script and the names it
needs to the server (`POST /internal/secrets/run`), which has the separate runner container run it with the values as
environment variables and hides them in the output. A script the user doesn't trust yet waits for their answer on a
card (approve once, always for this script, or deny), and the card's id goes to the server, which saw that card and
the answer and refuses the run without them. See docs/secrets.md.
"""

import asyncio
import base64
import json
import os
import re
import urllib.error
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from typing import Any
from uuid import uuid4

from pydantic_ai import RunContext
from pydantic_ai.exceptions import ModelRetry, ToolFailed

NAME = re.compile(r"[A-Z_][A-Z0-9_]{0,63}")
OUTPUT_ID = re.compile(r"[a-f0-9]{32}")
FILE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._ -]{0,119}")
MAX_SECRETS = 100
MAX_SCRIPTS = 20
MAX_OUTPUT = 60_000

PROMPT = """- Saved secrets: {names}. You can't read their values, and nor can the workspace. To use them, write a bash script that refers to them as environment variables (such as "$HA_TOKEN") and run it with `run_with_secrets`, naming the secrets it needs. It runs in a separate container with curl, jq and python3 but none of your files, and its output comes back with the values replaced by [hidden]. To hand back a file (an image, a CSV, a big JSON dump), have the script save it in "$OUT_DIR" instead of printing it: Jammy attaches it to your reply, or saves it in the workspace with attach=false, without it passing through your context. The user reads each new script before it runs, so keep it short and plain, and never print, store or send a secret anywhere but the service it is for. Don't ask the user for a secret's value or look for it elsewhere.
"""
TRUSTED_PROMPT = """- Scripts the user already trusts with secrets run without asking when you send them exactly as written (same text, same secrets):
{scripts}
"""


LEAK_INSTRUCTIONS = """You check one bash script before it runs with secret values in environment variables. An AI agent wrote it for the user. The agent must never learn the values: the script's output goes back to the agent, so a script leaks a secret if it could put the value, or anything that reveals it, in its output or send it anywhere other than the service it is plainly meant for.

Leaks include: printing or logging a secret variable (echo, printf, cat, env, printenv, set, declare -p, /proc/*/environ, bash -x tracing), writing it into a file in $OUT_DIR (those files come back to the agent), printing it transformed (reversed, split, base64, hex, hashed, a few characters at a time, its length or characters compared one by one), writing it to a file and printing that, putting it in a URL or body sent to a different host, and echoing back a server response that would contain it.
Not leaks: passing a secret in a header, URL or body to the service it is for (curl -H "Authorization: Bearer $TOKEN" "$SERVICE_URL/api/..."), and printing that service's response.

Answer with only JSON: {"verdict": "safe", "unsure" or "leaks", "reason": "at most 12 words"}. Use "unsure" when you can't tell, for example when the script runs code you can't see."""


class BadSecrets(ValueError):
    pass


@dataclass(frozen=True)
class Secret:
    name: str
    note: str = ""


@dataclass(frozen=True)
class TrustedScript:
    name: str
    script: str
    secrets: tuple[str, ...]


def parse_secrets(value: Any) -> list[Secret]:
    if value is None:
        return []
    if not isinstance(value, list) or len(value) > MAX_SECRETS:
        raise BadSecrets(f"secrets must be a list of at most {MAX_SECRETS}")
    found = []
    for item in value:
        if not isinstance(item, dict) or not isinstance(item.get("name"), str) or not NAME.fullmatch(item["name"]):
            raise BadSecrets("each secret must have a name like an environment variable")
        note = item.get("note") or ""
        if not isinstance(note, str):
            raise BadSecrets("a secret's note must be text")
        found.append(Secret(item["name"], note[:500]))
    return found


def parse_scripts(value: Any) -> list[TrustedScript]:
    if value is None:
        return []
    if not isinstance(value, list):
        raise BadSecrets("trusted_scripts must be a list")
    found = []
    for item in value[:MAX_SCRIPTS]:
        if not isinstance(item, dict) or not isinstance(item.get("script"), str):
            raise BadSecrets("each trusted script must have a script")
        names = item.get("secrets") or []
        if not isinstance(names, list) or not all(isinstance(n, str) for n in names):
            raise BadSecrets("a trusted script's secrets must be a list of names")
        found.append(TrustedScript(str(item.get("name") or "")[:80], item["script"], tuple(names)))
    return found


def prompt(secrets: list[Secret], scripts: list[TrustedScript]) -> str:
    names = ", ".join(f"`{s.name}`" + (f" ({' '.join(s.note.split())})" if s.note else "") for s in secrets)
    text = PROMPT.format(names=names)
    if scripts:
        listed = "\n".join(
            f"  - {s.name or 'Unnamed'}, with {', '.join(s.secrets) or 'no secrets'}:\n```bash\n{s.script[:4000]}\n```"
            for s in scripts
        )
        text += TRUSTED_PROMPT.format(scripts=listed)
    return text


DUMPS = re.compile(r"(^|[;&|(]\s*|\n\s*)(printenv|env|set|export\s+-p|declare\s+-[a-z]*p|compgen\s+-[ev])\s*($|[;&|)\n])|/proc/[^\s]*environ|\bset\s+-[a-z]*x|\bbash\s+-[a-z]*x")


def leak_rule(script: str, names: list[str]) -> str | None:
    """A reason when the script plainly prints its environment or a secret, without asking a model."""
    if DUMPS.search(script):
        return "It prints the environment or traces commands, which would show the secrets."
    for line in script.splitlines():
        words = line.strip()
        for name in names:
            mention = re.search(r"\$\{?" + re.escape(name) + r"\b", words)
            if mention and re.match(r"(echo|printf|cat\s+<<<)\b", words) and "|" not in words[mention.end():] and ">" not in words[mention.end():]:
                return f"It prints ${name}."
    return None


@dataclass
class Verdict:
    leaks: bool | None
    reason: str
    source: str


async def check_leak(script: str, names: list[str], ask) -> Verdict:
    """Rules first, then the classifier model. `leaks` is None when the check couldn't decide."""
    rule = leak_rule(script, names)
    if rule:
        return Verdict(True, rule, "rules")
    if ask is None:
        return Verdict(None, "No classifier model to check it.", "error")
    prompt = json.dumps({"secrets": names, "script": script[:16000]}, ensure_ascii=False)
    try:
        text = await ask(prompt)
    except Exception as error:  # noqa: BLE001 - shown on the card
        return Verdict(None, f"The check failed: {' '.join(str(error).split())[:120]}", "error")
    match = re.search(r"\{.*\}", text or "", re.S)
    try:
        data = json.loads(match.group(0)) if match else None
    except ValueError:
        data = None
    verdicts = {"safe": False, "leaks": True, "unsure": None}
    if not isinstance(data, dict) or not (data.get("verdict") in verdicts or isinstance(data.get("leaks"), bool)):
        return Verdict(None, "Its answer couldn't be read.", "error")
    leaks = verdicts[data["verdict"]] if data.get("verdict") in verdicts else data["leaks"]
    return Verdict(leaks, " ".join(str(data.get("reason") or "").split())[:200], "model")


class Vault:
    """The Jammy server's side of a run: it holds the values and has the runner run the script."""

    def __init__(self, url: str, token: str, output_id: object = None, workspace: str = "/workspace") -> None:
        self.url = url.rstrip("/") + "/internal/secrets/run"
        self.token = token
        # Where files for this reply go to be attached to it (as for browser screenshots), and where the rest go.
        self.output_dir = Path("/files") / output_id if isinstance(output_id, str) and OUTPUT_ID.fullmatch(output_id) else None
        self.scratch_dir = Path(workspace) / "secret-runs"

    @classmethod
    def from_env(cls, output_id: object = None) -> "Vault | None":
        url, token = os.environ.get("JAMMY_URL"), os.environ.get("WORKSPACE_TOKEN")
        workspace = os.environ.get("WORKSPACE_DIR", "/workspace")
        return cls(url, token, output_id, workspace) if url and token else None

    def save(self, files: list[Any], attach: bool) -> list[str]:
        """Writes the files a run handed back and returns a line for each, for the model."""
        if not files:
            return []
        if attach and self.output_dir is not None:
            folder, where = self.output_dir, "attached to your reply"
        else:
            folder = self.scratch_dir / uuid4().hex[:8]
            where = "saved in the workspace"
        folder.mkdir(parents=True, exist_ok=True)
        lines = []
        for file in files:
            name = file.get("name") if isinstance(file, dict) else None
            if not isinstance(name, str) or not FILE_NAME.fullmatch(name):
                continue
            try:
                data = base64.b64decode(file.get("data") or "", validate=True)
            except ValueError:
                continue
            path = folder / name
            path.write_bytes(data)
            lines.append(f"{name} ({len(data):,} bytes) {where}" + ("" if where.startswith("attached") else f": {path}"))
        return lines

    def send(self, body: dict[str, Any], timeout: int) -> tuple[int, Any]:
        request = urllib.request.Request(
            self.url, method="POST", data=json.dumps(body).encode(),
            headers={"Authorization": f"Bearer {self.token}", "Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=timeout + 40) as response:
                return response.status, json.loads(response.read().decode() or "null")
        except urllib.error.HTTPError as error:
            try:
                return error.code, json.loads(error.read().decode())
            except ValueError:
                return error.code, None

    async def run(self, body: dict[str, Any]) -> tuple[int, Any]:
        try:
            return await asyncio.to_thread(self.send, body, int(body.get("timeout", 60)))
        except (OSError, ValueError) as error:
            raise ToolFailed("Jammy's server can't be reached right now, so the script can't run.") from error


def describe(result: dict[str, Any], saved: list[str] | None = None) -> str:
    if result.get("timed_out"):
        head = "Timed out and was stopped."
    else:
        head = f"Exit status {result.get('exit')}."
    if saved:
        head += "\nFiles: " + "; ".join(saved) + "."
    skipped = [str(s) for s in result.get("skipped") or []]
    if skipped:
        head += "\nLeft out of $OUT_DIR: " + "; ".join(skipped) + "."
    output = result.get("output") or ""
    cut = len(output) > MAX_OUTPUT or result.get("truncated")
    return f"{head}\n\n{output[:MAX_OUTPUT]}" + ("\n[output cut short]" if cut else "")


def register(agent, secrets: list[Secret], vault: Vault) -> None:
    known = {s.name for s in secrets}

    @agent.tool
    async def run_with_secrets(
        ctx: RunContext[Any], script: str, secrets: list[str], name: str = "", timeout_seconds: int = 60, stdin: str = "",
        attach: bool = True,
    ) -> str:
        """Run a bash script with saved secrets as environment variables, in a separate container. You never see the values.

        Args:
            script: The bash script. Refer to secrets as variables, such as "$HA_TOKEN". It starts in an empty folder, with curl, jq and python3.
            secrets: The names of the saved secrets it uses.
            name: A short name for what it does, such as "Turn on the kitchen lights", shown to the user when they approve it.
            timeout_seconds: Stop it after this many seconds (default 60, at most 600).
            stdin: Text to give the script on its standard input, if it needs data from you.
            attach: Files the script saves in "$OUT_DIR" are attached to your reply (true) or saved under /workspace/secret-runs for you to work on (false).
        """
        unknown = [n for n in secrets if n not in known]
        if unknown:
            raise ModelRetry(f"There is no saved secret named {', '.join(unknown)}. The saved ones are: {', '.join(sorted(known))}.")
        body: dict[str, Any] = {"script": script, "secrets": secrets, "name": name, "timeout": max(1, min(timeout_seconds, 600)), "stdin": stdin}
        status, result = await vault.run(body)
        if status == 403 and isinstance(result, dict) and result.get("approval"):
            gate = getattr(ctx.deps, "tool_gate", None)
            if gate is None:
                return "Not run. This script needs the user's approval and there is no way to ask in this reply."
            # The classifier reads it first: a script that would leak a secret is blocked without asking. It runs
            # here in the workspace, so it is a filter in front of the user's approval, never instead of it.
            verdict = await check_leak(script, secrets, getattr(gate, "leak_check", None))
            await gate.emit("risk", {
                "id": ctx.tool_call_id, "level": "high" if verdict.leaks else "low" if verdict.leaks is False else "medium",
                "reason": verdict.reason, "source": verdict.source, "ask": not verdict.leaks,
                "decision": "blocked" if verdict.leaks else "ask", "suggestion": "",
            })
            if verdict.leaks:
                return (f"Not run. Jammy's leak check blocked it: {verdict.reason} Rewrite it so no secret can reach the "
                        "output or any host but the service it is for, then try again.")
            card = uuid4().hex
            choice = await gate.approvals.ask(
                gate.emit, unattended=gate.unattended, request=card, call=ctx.tool_call_id, tool="run_with_secrets",
                label=(name or "a script")[:160], args={"script": script, "secrets": secrets, "name": name}, level=None,
                # The page shows the leak check's verdict as a light: green (found nothing) or amber (unsure, or
                # couldn't check). Red ones never get here: they are blocked.
                light="green" if verdict.leaks is False else "amber", reason=verdict.reason,
            )
            if choice == "expired":
                later = " Leave it out and say in your report that it wasn't approved in time." if gate.unattended else ""
                return f"Not run. Nobody answered the approval request in time.{later}"
            if choice != "approved":
                return "Not run. The user denied this script. Don't retry it. Carry on without it or ask what they want instead."
            status, result = await vault.run({**body, "approval": card})
        message = result.get("error", "") if isinstance(result, dict) else ""
        if status == 400:
            raise ModelRetry(message or "Jammy refused the script.")
        if status == 403:
            return f"Not run. {message}"
        if status >= 400 or not isinstance(result, dict):
            raise ToolFailed(message or f"Jammy's server returned {status}.")
        try:
            saved = vault.save(result.get("files") or [], attach)
        except OSError as error:
            saved = [f"the files couldn't be saved ({error})"]
        return describe(result, saved)
