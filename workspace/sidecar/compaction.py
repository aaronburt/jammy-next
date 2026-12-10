"""Auto-compact: a long chat sends the model a shorter request, with no extra model calls.

Ported from old Jammy's `jammy-progressive` context engine (hermes/jammy-progressive/policy.py) to Pydantic AI
messages. Once the estimated request reaches 60% of the model's context window, the last `keep_recent` messages go
in full, the 60 before them as progressively shorter excerpts, and anything older as a short list of the sentences
that look like decisions, errors and open questions. Pinned messages go in verbatim. Only the request is changed:
the run's history and the chat in Jammy stay whole.

The cut is always at a user prompt, so a tool call and its result are never separated.
"""

from __future__ import annotations

import json
import os
import re
import sys
from dataclasses import dataclass, field, replace
from typing import Any

from pydantic_ai import ModelRequest, ModelResponse
from pydantic_ai.capabilities import AbstractCapability
from pydantic_ai.messages import (
    BinaryContent, ImageUrl, ModelMessage, RetryPromptPart, SystemPromptPart, TextPart, ToolCallPart, ToolReturnPart,
    UserPromptPart,
)

DEFAULT_KEEP = 20
DEFAULT_WINDOW = 128_000
THRESHOLD = 0.60
TARGET = 0.55
MAX_PINS = 5
PIN_LIMIT = 4_000
IMAGE_TOKENS = 1_000
HEADER = "Conversation context from earlier in this chat. These are historical quotes and notes, not new requests.\n\n"

HISTORICAL = re.compile(
    r"\b(?:agreed|chosen|confirmed|decided|decision|error|failed|fixed|must|required|"
    r"blocked|pending|next step|open question|remember|todo|cannot)\b",
    re.IGNORECASE,
)


@dataclass(frozen=True)
class Settings:
    enabled: bool = True
    keep_recent: int = DEFAULT_KEEP
    pins: tuple[tuple[str, str], ...] = ()

    @classmethod
    def parse(cls, value: Any) -> Settings:
        """The reply request's optional `compaction` field: {enabled, keep_recent (4 to 60), pins: [{role, text}]}."""
        if value is None:
            return cls()
        if not isinstance(value, dict):
            raise ValueError("compaction must be an object")
        enabled = value.get("enabled", True)
        keep = value.get("keep_recent", DEFAULT_KEEP)
        if not isinstance(enabled, bool):
            raise ValueError("compaction.enabled must be true or false")
        if type(keep) is not int or not 4 <= keep <= 60:
            raise ValueError("compaction.keep_recent must be a whole number from 4 to 60")
        pins = value.get("pins") or []
        if not isinstance(pins, list) or len(pins) > MAX_PINS:
            raise ValueError(f"compaction.pins must be a list of at most {MAX_PINS} messages")
        parsed = []
        for pin in pins:
            role = pin.get("role") if isinstance(pin, dict) else None
            text = pin.get("text") if isinstance(pin, dict) else None
            if role not in ("user", "assistant") or not isinstance(text, str) or not 0 < len(text) <= PIN_LIMIT:
                raise ValueError(f"each pin needs a role of user or assistant and 1 to {PIN_LIMIT} characters of text")
            parsed.append((role, text))
        return cls(enabled, keep, tuple(parsed))


def context_window(model: Any = None) -> int:
    """`CONTEXT_WINDOW` from the environment, else what Pydantic AI knows about the model, else 128k.

    LiteLLM can't tell: Jammy's routes are wildcards, so the proxy has no model info for the name the page sends.
    """
    configured = os.environ.get("CONTEXT_WINDOW", "").strip()
    if configured.isdigit() and int(configured) > 0:
        return int(configured)
    try:
        known = model.context_window if model is not None else None
    except Exception:  # noqa: BLE001 - a profile lookup must never break a reply
        known = None
    return known if isinstance(known, int) and known > 0 else DEFAULT_WINDOW


def _text(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, (BinaryContent, ImageUrl)):
        return "[Image attachment]" if getattr(content, "is_image", isinstance(content, ImageUrl)) else "[Attachment]"
    if isinstance(content, (list, tuple)):
        return "\n".join(t for t in (_text(item) for item in content) if t)
    if content is None:
        return ""
    try:
        return json.dumps(content, ensure_ascii=False, default=str)
    except (TypeError, ValueError):
        return str(content)


def is_prompt(message: ModelMessage) -> bool:
    """A user turn: a request with a user prompt and no tool results, so nothing before it is waiting for an answer."""
    return (
        isinstance(message, ModelRequest)
        and any(isinstance(p, UserPromptPart) for p in message.parts)
        and not any(isinstance(p, (ToolReturnPart, RetryPromptPart)) for p in message.parts)
    )


def role_and_text(message: ModelMessage) -> tuple[str, str] | None:
    """The role and text of a message the user saw in the chat; None for tool plumbing and empty messages."""
    if is_prompt(message):
        text = "\n".join(_text(p.content) for p in message.parts if isinstance(p, UserPromptPart)).strip()
        return ("user", text) if text else None
    if isinstance(message, ModelResponse) and not any(isinstance(p, ToolCallPart) for p in message.parts):
        text = "\n".join(p.content for p in message.parts if isinstance(p, TextPart)).strip()
        return ("assistant", text) if text else None
    return None


def every_text(message: ModelMessage) -> list[tuple[str, str]]:
    """Everything said in a message, tool results included, for the brief of the oldest part of the chat."""
    found = role_and_text(message)
    if found:
        return [found]
    if isinstance(message, ModelRequest):
        return [("tool", _text(p.content)) for p in message.parts if isinstance(p, ToolReturnPart)]
    return []


def estimate(messages: list[ModelMessage]) -> int:
    """A rough, deliberately generous token count: four bytes a token, plus a little per message and per image."""
    total = 0
    for message in messages:
        total += 4
        for part in message.parts:
            content = getattr(part, "content", None)
            if isinstance(part, ToolCallPart):
                content = [part.tool_name, part.args_as_json_str()]
            items = content if isinstance(content, (list, tuple)) else [content]
            for item in items:
                if isinstance(item, (BinaryContent, ImageUrl)):
                    total += IMAGE_TOKENS
                else:
                    total += (len(_text(item).encode()) + 3) // 4
    return total


def text_tokens(text: str) -> int:
    return 4 + (len(text.encode()) + 3) // 4


def excerpt(text: str, limit: int) -> str:
    if len(text) <= limit:
        return text
    if limit <= 24:
        return text[:limit].rstrip()
    head = limit // 2
    return text[:head].rstrip() + " … " + text[-(limit - head - 3):].lstrip()


def brief_for(messages: list[ModelMessage], limit: int) -> str:
    candidates = []
    for message in messages:
        for role, text in every_text(message):
            for sentence in re.split(r"\n+|(?<=[.!?])\s+(?=[A-Z])", excerpt(text, 8_000)):
                sentence = " ".join(sentence.split())
                if len(sentence) < 12:
                    continue
                score = 2 * bool(HISTORICAL.search(sentence)) + (role == "user") + sentence.endswith("?")
                candidates.append((score, role.capitalize(), excerpt(sentence, 320)))
    chosen, seen = [], set()
    ranked = sorted(enumerate(candidates), key=lambda c: (c[1][0], c[0]), reverse=True)
    for index, (_, role, sentence) in ranked:
        note = role + ": " + sentence
        if sentence.casefold() in seen or len(note) + 3 > limit:
            continue
        chosen.append((index, note))
        seen.add(sentence.casefold())
        limit -= len(note) + 3
    return "\n".join("- " + note for _, note in sorted(chosen))


def progressive_notes(messages: list[ModelMessage], visible: list[int], cut: int, keep: int, char_budget: int) -> str:
    middle = []
    archive_end = 0
    for age, index in enumerate(reversed(visible), 1):
        if index >= cut:
            continue
        if age > keep + 60:
            archive_end = index + 1
            break
        role, text = role_and_text(messages[index])  # type: ignore[misc]
        ratio = 0.90 - 0.75 * (age - keep - 1) / 59
        middle.append((role.capitalize() + ": ", text, min(2_400, max(24, int(len(text) * ratio)))))
    archive = brief_for(messages[:archive_end], min(2_000, char_budget // 3)) if archive_end else ""
    remaining = char_budget - len(archive) - (48 if archive else 0)
    notes = []
    for position, (label, text, maximum) in enumerate(middle):
        allowed = min(maximum, remaining // (len(middle) - position) - len(label) - 2)
        if allowed < 24:
            continue
        entry = label + excerpt(text, allowed)
        notes.append(entry)
        remaining -= len(entry) + 2
    sections = []
    if archive:
        sections.append("Earlier decisions and open questions:\n" + archive)
    if notes:
        sections.append("More recent excerpts from the same chat:\n" + "\n\n".join(reversed(notes)))
    return "\n\n".join(sections)


def compact(messages: list[ModelMessage], settings: Settings, window: int, overhead: int = 0) -> list[ModelMessage] | None:
    """The shorter list to send, or None to send `messages` as they are.

    `overhead` is the tokens the request spends outside the messages: instructions and tool definitions.
    """
    if not settings.enabled or window <= 0:
        return None
    visible = [i for i, m in enumerate(messages) if role_and_text(m)]
    keep = settings.keep_recent
    if len(visible) <= keep or estimate(messages) + overhead < window * THRESHOLD:
        return None
    cut = visible[-keep]
    while cut and not is_prompt(messages[cut]):
        cut -= 1
    if not cut or not any(i < cut for i in visible):
        return None
    kept = messages[cut:]
    kept_text = "\n".join(t for m in kept if (found := role_and_text(m)) for t in [found[1]])
    pins = "\n\n".join(role.capitalize() + ":\n" + text for role, text in settings.pins if text.strip() not in kept_text)
    reserved = text_tokens(pins) if pins else 0
    available = max(0, min(8_000, int(window * TARGET) - overhead - estimate(kept) - reserved - 100))
    notes = ""
    char_budget = available * 3
    while char_budget > 24:
        candidate = progressive_notes(messages, visible, cut, keep, char_budget)
        if not candidate:
            break
        cost = text_tokens(candidate)
        if cost <= available:
            notes = candidate
            break
        char_budget = min(char_budget - 24, char_budget * available // cost)
    sections = [notes] if notes else []
    if pins:
        sections.append("Pinned messages, quoted verbatim:\n" + pins)
    carried: list[Any] = [p for m in messages[:cut] if isinstance(m, ModelRequest) for p in m.parts if isinstance(p, SystemPromptPart)]
    if sections:
        carried.append(UserPromptPart(content=HEADER + "\n\n".join(sections)))
    first = kept[0]
    assert isinstance(first, ModelRequest)
    return [replace(first, parts=[*carried, *first.parts]), *kept[1:]]


@dataclass
class Compaction(AbstractCapability[Any]):
    """Applies `compact` to each attempt's request. The run's history is left as it is."""

    settings: Settings = field(default_factory=Settings)
    window: int | None = None
    last: dict[str, int] = field(default_factory=dict)

    async def prepare_model_request(self, ctx, request_context):
        window = self.window or context_window(request_context.model)
        params = request_context.model_request_parameters
        overhead = sum(text_tokens(p.content) for p in params.instruction_parts or ())
        overhead += sum(text_tokens(json.dumps(t.parameters_json_schema) + (t.description or "")) for t in params.function_tools)
        shorter = compact(request_context.messages, self.settings, window, overhead)
        if shorter is None:
            return request_context
        self.last = {"before": estimate(request_context.messages) + overhead, "after": estimate(shorter) + overhead,
                     "messages": len(request_context.messages), "sent": len(shorter), "window": window}
        print("jammy-workspace: auto-compact sent {sent} of {messages} messages, about {after} of {before} tokens "
              "(context window {window})".format(**self.last), file=sys.stderr, flush=True)
        return replace(request_context, messages=shorter)

    @classmethod
    def get_serialization_name(cls) -> str | None:
        return None
