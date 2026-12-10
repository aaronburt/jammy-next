import asyncio
import os
import time
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from typing import Any
from uuid import uuid4

from .risk import LEVELS, Ask, Risk, classify, classify_tool

APPROVAL_SECONDS = 600
# A scheduled job runs with nobody watching, so its requests wait much longer for someone to open the job's chat.
UNATTENDED_SECONDS = 12 * 3600
CHOICES = {"once": "approved", "deny": "denied"}
Emit = Callable[[str, dict[str, Any]], Awaitable[None]]


class Approvals:
    def __init__(self, timeout: float = APPROVAL_SECONDS, unattended_timeout: float | None = None) -> None:
        self.timeout = timeout
        self.unattended_timeout = UNATTENDED_SECONDS if unattended_timeout is None else unattended_timeout
        self.open: dict[str, asyncio.Future[str]] = {}

    async def ask(self, emit: Emit, unattended: bool = False, **details: Any) -> str:
        """Emits an `approval` event and waits for its answer: `approved`, `denied` or `expired`. A scheduled job's
        request (`unattended`) waits longer, and says so, since nobody is watching when it is made."""
        request = uuid4().hex
        answer: asyncio.Future[str] = asyncio.get_running_loop().create_future()
        self.open[request] = answer
        wait = self.unattended_timeout if unattended else self.timeout
        try:
            await emit("approval", {"id": request, **details, "unattended": unattended, "expires": int(time.time() + wait)})
            try:
                choice = await asyncio.wait_for(answer, wait)
            except asyncio.TimeoutError:
                choice = "expired"
        finally:
            self.open.pop(request, None)
        await emit("approval.resolved", {"id": request, "choice": choice})
        return choice

    def decide(self, request: str, choice: str) -> bool:
        answer = self.open.get(request)
        if answer is None or answer.done() or choice not in CHOICES:
            return False
        answer.set_result(CHOICES[choice])
        return True


def default_mode() -> str:
    """The classifier's mode when the page hasn't chosen one: `off` or `auto`.

    `SHELL_RISK` is off (the default), auto, high or medium. `high` and `medium` mean auto with that threshold."""
    value = os.environ.get("SHELL_RISK", "off").strip().lower() or "off"
    if value not in ("off", "auto", *LEVELS[1:]):
        raise SystemExit(f"jammy-workspace: SHELL_RISK must be off, auto, high or medium, not {value!r}")
    return "off" if value == "off" else "auto"


def ask_at() -> str:
    """The lowest rating that needs approval in Auto mode: `high`, or `medium` when SHELL_RISK=medium."""
    return "medium" if os.environ.get("SHELL_RISK", "").strip().lower() == "medium" else "high"


def risk_level(requested: object = None) -> str | None:
    """The threshold to ask at for this reply, or None when the classifier is off. `requested` is the mode the Jammy
    server chose (the Settings toggle), falling back to the SHELL_RISK default."""
    mode = requested if requested in ("auto", "off") else default_mode()
    return ask_at() if mode == "auto" else None


@dataclass
class ShellGate:
    approvals: Approvals
    ask_at: str
    ask_model: Ask | None
    emit: Emit
    unattended: bool = False
    # Paths a command may not touch without an answer, whatever it is rated (Discord: the memory folder).
    guarded: tuple[str, ...] = ()

    def needs_approval(self, risk: Risk) -> bool:
        return risk.failed or LEVELS.index(risk.level) >= LEVELS.index(self.ask_at)

    async def check(self, call_id: str, command: str, cwd: str) -> tuple[Risk, str | None]:
        risk = await classify(command, cwd, self.ask_model)
        touched = next((path for path in self.guarded if path in command), None)
        if touched is not None and not self.needs_approval(risk):
            risk = Risk(max(risk.level, "medium", key=LEVELS.index), f"It touches {touched}, Jammy's memory folder, which a Discord chat can't read or change without approval.", source="rules")
            asking = True
        else:
            asking = self.needs_approval(risk)
        # The page shows the rating on the tool's card, whether or not it needs an answer. `id` is the tool call's ID.
        await self.emit("risk", {"id": call_id, "level": risk.level, "reason": risk.reason, "source": risk.source, "ask": asking})
        if not asking:
            return risk, None
        why = f"Jammy rated it {risk.level} risk: {risk.reason}"
        choice = await self.approvals.ask(
            self.emit, unattended=self.unattended, call=call_id, tool="shell", label=" ".join(command.split())[:160], args={"command": command},
            level=risk.level, reason=risk.reason,
        )
        if choice == "approved":
            return risk, None
        if choice == "expired":
            return risk, f"Not run. Nobody answered the approval request in time. {why}{LATER if self.unattended else ''}"
        return risk, f"Not run. The user denied this command. {why} Don't retry it. Carry on without it or ask what they want instead."


APPROVAL_POLICIES = ("risky", "always", "never")
# Added to an expired request's refusal in a scheduled job, whose report is read later.
LATER = " Leave it out and say in your report that it wasn't approved in time."


@dataclass
class ToolGate:
    """Checks MCP tool calls. These act outside the workspace (real devices, accounts and services), so each server has
    its own policy: `risky` follows the risk check (rated like shell commands while it is on, unchecked while it is off),
    `always` asks before every call whatever the check says, and `never` trusts the server."""

    approvals: Approvals
    ask_at: str | None
    ask_model: Ask | None
    emit: Emit
    unattended: bool = False

    async def check(
        self, call_id: str, policy: str, server: str, tool: str, name: str, description: str, args: dict[str, Any],
        read_only: bool,
    ) -> str | None:
        """None when the call may run, otherwise the reason it didn't, for the model. `tool` is the server's own name for
        the tool and `name` the one the agent sees."""
        if policy == "never" or (policy != "always" and self.ask_at is None):
            return None
        if policy == "always":
            level, why = None, f"{server} is set to ask before every call."
        else:
            risk = await classify_tool(server, tool, description, args, read_only, self.ask_model)
            asking = risk.failed or LEVELS.index(risk.level) >= LEVELS.index(self.ask_at or "high")
            await self.emit("risk", {"id": call_id, "level": risk.level, "reason": risk.reason, "source": risk.source, "ask": asking})
            if not asking:
                return None
            level, why = risk.level, f"Jammy rated it {risk.level} risk: {risk.reason}"
        choice = await self.approvals.ask(
            self.emit, unattended=self.unattended, call=call_id, tool=name, server=server, label=tool, args=args, level=level,
            reason=why if level is None else why.partition(": ")[2],
        )
        if choice == "approved":
            return None
        if choice == "expired":
            return f"Not called. Nobody answered the approval request in time. {why}{LATER if self.unattended else ''}"
        return f"Not called. The user denied this call. {why} Don't retry it. Carry on without it or ask what they want instead."


# Tools that read or change what Jammy keeps about the user. In a chat from outside Jammy's page (Discord) each call
# waits for an approval first, and the memory index is left out of the prompt.
GUARDED_TOOLS = {
    "recall": "Discord chats can't read Jammy's memory without approval.",
    "remember": "Discord chats can't change Jammy's memory without approval.",
    "forget": "Discord chats can't change Jammy's memory without approval.",
    "schedule_job": "Discord chats can't schedule jobs without approval.",
    "cancel_job": "Discord chats can't delete scheduled jobs without approval.",
}


@dataclass
class ChannelGuard:
    """The rules for a reply that came from Discord rather than Jammy's page: the tools in `GUARDED_TOOLS` ask first."""

    approvals: Approvals
    emit: Emit
    tools: dict[str, str] = field(default_factory=lambda: dict(GUARDED_TOOLS))

    async def check(self, call_id: str | None, tool: str, label: str, args: dict[str, Any]) -> str | None:
        """None when the call may run, otherwise what to tell the model."""
        reason = self.tools.get(tool)
        if reason is None:
            return None
        choice = await self.approvals.ask(self.emit, call=call_id, tool=tool, label=label, args=args, level=None, reason=reason)
        if choice == "approved":
            return None
        if choice == "expired":
            return f"Not done. Nobody answered the approval request in time. {reason}"
        return f"Not done. The user denied this. {reason} Don't retry it. Carry on without it."


async def guarded(ctx: Any, tool: str, label: str, args: dict[str, Any]) -> None:
    """Waits for the user's answer when the reply's channel rules (Discord) say this tool asks first. Raises the
    refusal for the model when it may not run."""
    guard = getattr(ctx.deps, "guard", None)
    if guard is not None:
        refusal = await guard.check(ctx.tool_call_id, tool, label, args)
        if refusal:
            raise ToolRefused(refusal)


class ToolRefused(Exception):
    """A tool call the user didn't approve. The message is the tool's result, so the model reads why."""
