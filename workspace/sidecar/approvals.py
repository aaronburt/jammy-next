"""Asking the user before a risky shell command runs, in the style of MCP elicitation.

The tool that wants approval emits an `approval` event on the reply's stream and waits. The page shows a card; its answer
arrives as `POST /approval`, which wakes the tool, and the same run carries on. Nothing is stored: if the reply ends or is
stopped while a request is open, the request goes with it.
"""
import asyncio
import os
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Any
from uuid import uuid4

from .risk import LEVELS, Ask, Risk, classify

APPROVAL_SECONDS = 600
CHOICES = {"once": "approved", "deny": "denied"}
Emit = Callable[[str, dict[str, Any]], Awaitable[None]]


class Approvals:
    """Open approval requests, shared by every reply in this sidecar."""

    def __init__(self, timeout: float = APPROVAL_SECONDS) -> None:
        self.timeout = timeout
        self.open: dict[str, asyncio.Future[str]] = {}

    async def ask(self, emit: Emit, **details: Any) -> str:
        """Returns "approved", "denied" or "expired" once the user answers or the time is up."""
        request = uuid4().hex
        answer: asyncio.Future[str] = asyncio.get_running_loop().create_future()
        self.open[request] = answer
        try:
            await emit("approval", {"id": request, **details})
            try:
                choice = await asyncio.wait_for(answer, self.timeout)
            except asyncio.TimeoutError:
                choice = "expired"
        finally:
            self.open.pop(request, None)
        await emit("approval.resolved", {"id": request, "choice": choice})
        return choice

    def decide(self, request: str, choice: str) -> bool:
        """False when the request is unknown, already answered or expired."""
        answer = self.open.get(request)
        if answer is None or answer.done() or choice not in CHOICES:
            return False
        answer.set_result(CHOICES[choice])
        return True


def risk_level() -> str | None:
    """`SHELL_RISK` is off (the default), medium or high: the lowest rating that needs approval. None means off."""
    level = os.environ.get("SHELL_RISK", "off").strip().lower() or "off"
    if level == "off":
        return None
    if level not in LEVELS[1:]:
        raise SystemExit(f"jammy-workspace: SHELL_RISK must be off, medium or high, not {level!r}")
    return level


@dataclass
class ShellGate:
    """Rates each shell command and holds the ones at or above `ask_at` for approval."""

    approvals: Approvals
    ask_at: str
    ask_model: Ask | None
    emit: Emit
    # A scheduled job has no page to show a card on, so a command that would need approval is refused at once.
    unattended: bool = False

    def needs_approval(self, risk: Risk) -> bool:
        return risk.failed or LEVELS.index(risk.level) >= LEVELS.index(self.ask_at)

    async def check(self, call_id: str, command: str, cwd: str) -> tuple[Risk, str | None]:
        """The command's rating, and a message for the model when it must not run."""
        risk = await classify(command, cwd, self.ask_model)
        if not self.needs_approval(risk):
            return risk, None
        why = f"Jammy rated it {risk.level} risk: {risk.reason}"
        if self.unattended:
            return risk, f"Not run. This is an unattended scheduled job, so nobody can approve it. {why} Do something safer, or leave it out and say so in your report."
        choice = await self.approvals.ask(
            self.emit, call=call_id, tool="shell", label=" ".join(command.split())[:160], args={"command": command},
            level=risk.level, reason=risk.reason,
        )
        if choice == "approved":
            return risk, None
        if choice == "expired":
            return risk, f"Not run. Nobody answered the approval request in time. {why}"
        return risk, f"Not run. The user denied this command. {why} Don't retry it. Carry on without it or ask what they want instead."
