"""Self-raised effort: the agent can turn its own reasoning effort up when a task is harder than it looked.

Only while the person leaves effort on Auto, only upwards, and never past `EFFORT_MAX` in `.env` (low, medium or
high; default high). The new effort applies from the agent's next model request in the same reply; the Jammy server
keeps it (`raised` on the reply) so the rest of the chat stays at it. Changing effort keeps the provider's prompt
cache, which a model switch would lose, so this is the way up for "harder" and the router's reroute is for "private".
"""
import os
import sys
from dataclasses import dataclass, field, replace
from typing import Any, Literal

from pydantic_ai import Agent, RunContext, ToolReturn
from pydantic_ai.capabilities import AbstractCapability

EFFORTS = ("low", "medium", "high")
MAX_REASON = 200


def effort_cap() -> str:
    value = os.environ.get("EFFORT_MAX", "").strip().lower()
    if value and value not in EFFORTS:
        print(f"jammy-workspace: EFFORT_MAX={value!r} isn't low, medium or high, so high is used", file=sys.stderr)
    return value if value in EFFORTS else "high"


def above(effort: str | None, cap: str) -> list[str]:
    """The efforts the agent may still raise to: above `effort` (no effort counts as medium) and up to `cap`."""
    start = EFFORTS.index(effort) if effort in EFFORTS else 1
    return [e for e in EFFORTS[start + 1:] if EFFORTS.index(e) <= EFFORTS.index(cap)]


@dataclass
class Effort(AbstractCapability[Any]):
    """The reply's effort as it may change; registered as a tool on the agent and as a capability on the run."""

    current: str
    cap: str = "high"
    raised: list[dict[str, str]] = field(default_factory=list)

    @classmethod
    def for_reply(cls, effort: str | None, auto: bool) -> "Effort | None":
        """None when the person picked an effort, or when the chat is already at the cap."""
        cap = effort_cap()
        if not auto or not above(effort, cap):
            return None
        return cls(effort if effort in EFFORTS else "medium", cap)

    def register(self, agent: Agent) -> None:
        @agent.tool_plain
        def raise_effort(effort: Literal["medium", "high"], reason: str) -> str | ToolReturn[str]:
            """Think harder from your next step on, for the rest of this chat. Use it rarely: only when the task turns
            out clearly harder than your current reasoning effort suits (a subtle bug, tricky maths, a costly mistake
            to avoid), never for routine work or to look thorough. It can't go back down. The user sees the reason.

            Args:
                effort: The higher effort.
                reason: Why, in one short sentence the user will read.
            """
            allowed = above(self.current, self.cap)
            if effort not in allowed:
                return (f"Effort is already {self.current}" + (f", the most Jammy allows ({self.cap})." if not allowed else
                        f"; it can only go up, to {' or '.join(allowed)}."))
            reason = " ".join(str(reason).split())[:MAX_REASON] or "no reason given"
            change = {"from": self.current, "to": effort, "reason": reason}
            self.current = effort
            self.raised.append(change)
            return ToolReturn(f"Reasoning effort is now {effort} from your next step, for the rest of this chat.",
                              metadata={"effort": change})

    async def before_model_request(self, ctx, request_context):
        if not self.raised:
            return request_context
        settings = {**(request_context.model_settings or {}), "openai_reasoning_effort": self.current}
        return replace(request_context, model_settings=settings)

    @classmethod
    def get_serialization_name(cls) -> str | None:
        return None
