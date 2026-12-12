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
# `hide` and `allow` answer the privacy shield's cards (privacy.py).
# `always` answers a script card (secrets.py): approved now, and the Jammy server trusts that script from then on.
CHOICES = {"once": "approved", "always": "approved", "deny": "denied", "hide": "hide", "allow": "allow"}
Emit = Callable[[str, dict[str, Any]], Awaitable[None]]


class Approvals:
    def __init__(self, timeout: float = APPROVAL_SECONDS, unattended_timeout: float | None = None) -> None:
        self.timeout = timeout
        self.unattended_timeout = UNATTENDED_SECONDS if unattended_timeout is None else unattended_timeout
        self.open: dict[str, asyncio.Future[str]] = {}

    async def ask(self, emit: Emit, unattended: bool = False, request: str | None = None, **details: Any) -> str:
        """Emits an `approval` event and waits for its answer: `approved`, `denied` or `expired`. A scheduled job's
        request (`unattended`) waits longer, and says so, since nobody is watching when it is made. `request` is the
        card's id, when the caller needs it (a script run with secrets passes it to the Jammy server as proof of the answer)."""
        request = request or uuid4().hex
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


# The shell safety modes. Auto decides each rated call by itself (allowed, or blocked with a reason and a safer way for
# the agent), Approval holds risky calls for the user's answer, Off doesn't check.
MODES = ("auto", "approval", "off")
# `SHELL_RISK` values and the mode they choose. `auto` was the old name for Approval, so an existing .env keeps asking.
ENV_MODES = {"off": "off", "approval": "approval", "auto": "approval", "high": "approval", "medium": "approval", "hands-off": "auto"}


def default_mode() -> str:
    """The mode when the page hasn't chosen one: `auto`, `approval` or `off`.

    `SHELL_RISK` is off (the default), approval (or the old `auto`, or `high`), medium (Approval asking at medium) or
    hands-off (Auto)."""
    value = os.environ.get("SHELL_RISK", "off").strip().lower() or "off"
    if value not in ENV_MODES:
        raise SystemExit(f"jammy-workspace: SHELL_RISK must be off, approval, medium or hands-off, not {value!r}")
    return ENV_MODES[value]


def ask_at() -> str:
    """The lowest rating that is held (Approval) or blocked (Auto): `high`, or `medium` when SHELL_RISK=medium."""
    return "medium" if os.environ.get("SHELL_RISK", "").strip().lower() == "medium" else "high"


def reply_mode(requested: object = None) -> str:
    """The mode for this reply: the one the Jammy server chose (the Settings choice), falling back to SHELL_RISK."""
    return requested if requested in MODES else default_mode()


def risk_level(requested: object = None) -> str | None:
    """The threshold for this reply, or None when the check is off."""
    return ask_at() if reply_mode(requested) != "off" else None


def blocked(what: str, risk: Risk) -> str:
    """What Auto tells the agent about a call it blocked: why, and the safer way when there is one."""
    reason = risk.reason if risk.reason.endswith((".", "!", "?")) else risk.reason + "."
    if risk.failed:
        return (f"{what} Jammy's safety check is on Auto and couldn't rate it, so it was blocked: {reason} "
                "Try a plainer way the rules can clear (for example separate read-only commands), or carry on without it.")
    safer = f" Safer: {risk.suggestion}" if risk.suggestion else ""
    return (f"{what} Jammy's safety check (Auto) blocked it as {risk.level} risk: {reason}{safer} "
            "Try that safer way if it still does the job, otherwise carry on without it and tell the user what you "
            "wanted to do and why, so they can do it or change the safety mode.")


@dataclass
class ShellGate:
    approvals: Approvals
    ask_at: str
    ask_model: Ask | None
    emit: Emit
    unattended: bool = False
    # Paths a command may not touch without an answer, whatever it is rated (Discord: the memory folder).
    guarded: tuple[str, ...] = ()
    # Auto: decide by itself instead of asking.
    decide: bool = False
    # What the user asked for (risk.remit), which the classifier judges each command against.
    request: str = ""

    def needs_approval(self, risk: Risk) -> bool:
        return risk.failed or LEVELS.index(risk.level) >= LEVELS.index(self.ask_at)

    async def check(self, call_id: str, command: str, cwd: str) -> tuple[Risk, str | None]:
        risk = await classify(command, cwd, self.ask_model, self.request)
        touched = next((path for path in self.guarded if path in command), None)
        if touched is not None and not self.needs_approval(risk):
            risk = Risk(max(risk.level, "medium", key=LEVELS.index), f"It touches {touched}, Jammy's memory folder, which a Discord chat can't read or change without approval.", source="rules",
                        suggestion="Use the recall tool instead, which asks a trusted Discord user first.")
            held = True
        else:
            held = self.needs_approval(risk)
        decision = "allowed" if not held else "blocked" if self.decide else "ask"
        # The page shows the rating and what happened on the tool's card. `id` is the tool call's ID.
        await self.emit("risk", {
            "id": call_id, "level": risk.level, "reason": risk.reason, "source": risk.source, "ask": decision == "ask",
            "decision": decision, "suggestion": risk.suggestion,
        })
        if decision == "allowed":
            return risk, None
        if decision == "blocked":
            return risk, blocked("Not run.", risk)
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
    # Auto: a `risky` call is allowed or blocked without asking. `always` still asks, since the user chose that.
    decide: bool = False
    request: str = ""
    # Reads a script that would run with saved secrets for leaks before the user is asked (secrets.py), whatever the
    # shell safety mode.
    leak_check: Ask | None = None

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
            risk = await classify_tool(server, tool, description, args, read_only, self.ask_model, self.request)
            held = risk.failed or LEVELS.index(risk.level) >= LEVELS.index(self.ask_at or "high")
            decision = "allowed" if not held else "blocked" if self.decide else "ask"
            await self.emit("risk", {
                "id": call_id, "level": risk.level, "reason": risk.reason, "source": risk.source, "ask": decision == "ask",
                "decision": decision, "suggestion": risk.suggestion,
            })
            if decision == "allowed":
                return None
            if decision == "blocked":
                return blocked("Not called.", risk)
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
