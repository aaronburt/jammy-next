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
    def __init__(self, timeout: float = APPROVAL_SECONDS) -> None:
        self.timeout = timeout
        self.open: dict[str, asyncio.Future[str]] = {}

    async def ask(self, emit: Emit, **details: Any) -> str:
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

    def needs_approval(self, risk: Risk) -> bool:
        return risk.failed or LEVELS.index(risk.level) >= LEVELS.index(self.ask_at)

    async def check(self, call_id: str, command: str, cwd: str) -> tuple[Risk, str | None]:
        risk = await classify(command, cwd, self.ask_model)
        asking = self.needs_approval(risk)
        # The page shows the rating on the tool's card, whether or not it needs an answer. `id` is the tool call's ID.
        await self.emit("risk", {"id": call_id, "level": risk.level, "reason": risk.reason, "source": risk.source, "ask": asking})
        if not asking:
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
