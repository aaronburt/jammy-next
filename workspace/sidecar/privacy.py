"""The privacy shield: private details are swapped for placeholders such as {{ADDRESS_A}} in everything the workspace
sends to the model proxy, and swapped back in what comes back, before Jammy shows it or runs a tool with it.

Off unless the Jammy server sends `privacy` with a request (PRIVACY_SHIELD=on in .env). The server keeps the facts the
user taught it (`hide`) and the details they said may be sent (`allow`), outside the workspace so the agent can't read
or change them, and sends them with each request. The swap happens on the HTTP requests to the proxy (ShieldTransport),
so every model call made while a request is being served is covered: the agent, the router, the shell risk check,
auto-compact, the auto-memory digest and `/complete`.

Before a reply starts, the newest user message is screened (regular expressions for fixed formats, plus the local
detector when PRIVACY_DETECTOR is set). A detail the shield doesn't know yet is put to the user on a card: hide it
(it is remembered) or send it as is (also remembered). Scheduled jobs and Discord hide it for that chat without asking.
"""

from __future__ import annotations

import contextvars
import json
import os
import re
from uuid import uuid4
from collections.abc import AsyncIterator, Awaitable, Callable
from dataclasses import dataclass, field
from typing import Any

try:  # The openai package moved from httpx to httpx2; Jammy follows whichever it uses.
    import httpx2 as httpx
except ImportError:  # pragma: no cover
    import httpx  # type: ignore[no-redef]

LABEL = re.compile(r"^[A-Z][A-Z0-9_]{0,47}$")
PLACEHOLDER = re.compile(r"\{\{\s*([A-Z][A-Z0-9_]{0,47})\s*\}\}")
# Longest a placeholder can be, so a stream holds back no more than this while it might be one.
HOLD = 56
MAX_FACTS = 2000
MAX_SCREENED = 8

INSTRUCTIONS = ("Jammy's privacy shield is on: before anything reaches you, private details are replaced with "
                "placeholders such as {{ADDRESS_A}} or {{EMAIL_B}}, and Jammy puts the real values back locally in "
                "your replies and before your tool calls run. Use a placeholder exactly as written, braces included, "
                "wherever the real value belongs, in text and in tool arguments. Don't ask for, guess or comment on the "
                "real values.")


@dataclass
class Candidate:
    """A detail in a message that may be private: the text itself and what kind it is (EMAIL, ADDRESS, ...)."""

    value: str
    kind: str
    source: str = "rules"
    # The placeholder of a hidden detail this is part of ("Sam" in a hidden "Sam Ortiz"), hidden without asking.
    part_of: str | None = None


def _norm(value: str) -> str:
    return " ".join(value.split()).casefold()


def label_base(kind: str) -> str:
    base = re.sub(r"[^A-Z0-9]+", "_", kind.upper()).strip("_")[:36] or "DETAIL"
    return base if base[0].isalpha() else "D_" + base


def _letters(n: int) -> str:
    out = ""
    n += 1
    while n:
        n, rest = divmod(n - 1, 26)
        out = chr(65 + rest) + out
    return out


@dataclass
class Shield:
    """The facts for one request. `facts` maps each placeholder label to its real value."""

    facts: dict[str, str] = field(default_factory=dict)
    allowed: set[str] = field(default_factory=set)
    _pattern: re.Pattern[str] | None = field(default=None, init=False, repr=False)
    _by_value: dict[str, str] = field(default_factory=dict, init=False, repr=False)

    def __post_init__(self) -> None:
        self._derived: set[str] = set()
        for label in list(self.facts):
            self._add_parts(label)
        self._rebuild()

    def _add_parts(self, label: str) -> None:
        """A hidden name or street also reaches the model in pieces: "Rosalind" on its own, or "Calloway" from
        "31 Calloway Terrace". Each capitalised word of a name, and the street name of an address, is hidden too, as
        {LABEL_PART_A} and so on. These are matched case-sensitively, so a name like "May" doesn't hide "may"."""
        if "_PART" in label:
            return
        value = self.facts[label]
        if re.match(r"(PERSON|NAME|FRIEND|CONTACT)", label):
            words = [w for w in re.split(r"[\s-]+", value) if len(w) >= 3 and w[0].isupper() and w.isalpha()]
            if len(words) < 2:
                return
        elif re.match(r"(ADDRESS|HOME|STREET|LOCATION)", label):
            words = [w for w in re.findall(r"([A-Z][A-Za-z'-]{2,})\s+(?:" + STREET_WORDS + r")\b", value)]
        else:
            return
        taken = {_norm(v) for v in self.facts.values()}
        n = 0
        for word in words:
            if _norm(word) in taken:
                continue
            while f"{label}_PART_{_letters(n)}" in self.facts:
                n += 1
            self.facts[f"{label}_PART_{_letters(n)}"] = word
            self._derived.add(f"{label}_PART_{_letters(n)}")
            taken.add(_norm(word))

    @classmethod
    def parse(cls, value: Any) -> Shield | None:
        """The `privacy` object the Jammy server sends: {"facts": [{"label", "value"}], "allowed": [str]}. None when the
        server sent none (the shield is off)."""
        if not isinstance(value, dict):
            return None
        facts: dict[str, str] = {}
        for item in (value.get("facts") or [])[:MAX_FACTS]:
            if not isinstance(item, dict):
                continue
            label, text = item.get("label"), item.get("value")
            if isinstance(label, str) and LABEL.match(label) and isinstance(text, str) and len(text.strip()) >= 2:
                facts.setdefault(label, text.strip())
        allowed = {_norm(v) for v in (value.get("allowed") or [])[:MAX_FACTS] if isinstance(v, str) and v.strip()}
        return cls(facts, allowed)

    def _rebuild(self) -> None:
        self._by_value = {_norm(v): k for k, v in self.facts.items()}
        derived = {self.facts[label] for label in self._derived}
        values = sorted((v for v in self.facts.values() if v.split()), key=len, reverse=True)

        def alternative(v: str) -> str:
            # Word edges where the value starts or ends with a word character, so "Al" doesn't hide part of "Alps".
            body = r"\s+".join(re.escape(word) for word in v.split())
            body = (r"(?<!\w)" if re.match(r"\w", v) else "") + body + (r"(?!\w)" if re.search(r"\w$", v) else "")
            return f"(?-i:{body})" if v in derived else body

        self._pattern = re.compile("|".join(map(alternative, values)), re.IGNORECASE) if values else None

    def known(self, value: str) -> bool:
        key = _norm(value)
        return key in self._by_value or key in self.allowed

    def label_for(self, kind: str) -> str:
        base = label_base(kind)
        n = 0
        while f"{base}_{_letters(n)}" in self.facts:
            n += 1
        return f"{base}_{_letters(n)}"

    def hide(self, value: str, kind: str) -> str:
        """Adds a fact for the rest of this request and returns its label."""
        existing = self._by_value.get(_norm(value))
        if existing:
            return existing
        label = self.label_for(kind)
        self.facts[label] = value.strip()
        self._add_parts(label)
        self._rebuild()
        return label

    def allow(self, value: str) -> None:
        self.allowed.add(_norm(value))

    # The swap itself.

    def redact(self, text: str) -> str:
        if not self._pattern or not text:
            return text

        def swap(match: re.Match[str]) -> str:
            return "{{" + self._by_value.get(_norm(match.group(0)), "DETAIL") + "}}"

        return self._pattern.sub(swap, text)

    def restore(self, text: str, escape: bool = False) -> str:
        """Puts the real values back. `escape` writes them JSON-escaped, for text inside a JSON string (tool arguments)."""
        if not self.facts or "{{" not in text:
            return text

        def swap(match: re.Match[str]) -> str:
            value = self.facts.get(match.group(1))
            if value is None:
                return match.group(0)
            return json.dumps(value, ensure_ascii=False)[1:-1] if escape else value

        return PLACEHOLDER.sub(swap, text)

    def redact_json(self, value: Any) -> Any:
        return _walk(value, self.redact, self)

    def restore_json(self, value: Any) -> Any:
        return _walk(value, self.restore, self)


def _walk(value: Any, change: Callable[[str], str], shield: Shield, key: str = "") -> Any:
    if isinstance(value, str):
        if key == "arguments" and value[:1] in "{[":
            # Tool arguments are JSON inside a string: change the values inside it, then write it again.
            try:
                inner = json.loads(value)
            except ValueError:
                return change(value)
            return json.dumps(_walk(inner, change, shield), ensure_ascii=False)
        # Images and files travel as base64 data URLs; there is nothing to swap in them.
        return value if value.startswith("data:") else change(value)
    if isinstance(value, list):
        return [_walk(v, change, shield, key) for v in value]
    if isinstance(value, dict):
        return {k: _walk(v, change, shield, k) for k, v in value.items()}
    return value


# Screening a message for details the shield doesn't know yet.

def _luhn(digits: str) -> bool:
    total = 0
    for i, ch in enumerate(reversed(digits)):
        d = int(ch)
        if i % 2:
            d = d * 2 - 9 if d > 4 else d * 2
        total += d
    return total % 10 == 0


STREET_WORDS = ("Street|St|Road|Rd|Lane|Ln|Avenue|Ave|Drive|Dr|Close|Way|Court|Ct|Crescent|Cres|Place|Pl|Terrace|Grove|"
                "Gardens|Square|Mews|Boulevard|Blvd")

RULES: list[tuple[str, re.Pattern[str], Callable[[str], bool] | None]] = [
    ("EMAIL", re.compile(r"(?<![\w.+-])[\w.+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+(?!\w)"), None),
    ("CARD_NUMBER", re.compile(r"(?<!\d)(?:\d[ -]?){12,18}\d(?!\d)"),
     lambda v: _luhn(re.sub(r"\D", "", v))),
    ("IBAN", re.compile(r"(?<![A-Z0-9])[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?(?![A-Z0-9])"), None),
    ("PHONE", re.compile(r"(?<![\w+])(?:\+\d{1,3}[ -]?\(?\d{1,4}\)?(?:[ -]?\d{2,4}){2,4}|0\d{2,4}[ -]?\d{3,4}[ -]?\d{3,4})(?!\d)"),
     lambda v: 9 <= len(re.sub(r"\D", "", v)) <= 15),
    # A house number, one to three words and a street word: "123 Jury Lane", "4b St John's Road". Without the local
    # detector this is the only way a street address is spotted. Words like Park, Walk and Hill are left out because
    # "10 minute walk" and "5 car park" say nothing private.
    ("ADDRESS", re.compile(r"(?<![\w.,-])\d{1,5}[A-Za-z]?,?\s+(?:[A-Za-z][A-Za-z'.-]*\s+){1,3}(?:" + STREET_WORDS
                           + r")(?![\w-])", re.IGNORECASE), None),
    ("POSTCODE", re.compile(r"(?<![A-Za-z0-9])(?:[A-Z]{1,2}\d[A-Z\d]? ?\d[A-Z]{2})(?![A-Za-z0-9])"), None),
    ("NI_NUMBER", re.compile(r"(?<![A-Z0-9])[A-CEGHJ-PR-TW-Z]{2} ?\d{2} ?\d{2} ?\d{2} ?[A-D](?![A-Z0-9])"), None),
    ("SORT_CODE", re.compile(r"(?<![\d-])\d{2}-\d{2}-\d{2}(?![\d-])"), None),
]


def rule_candidates(text: str) -> list[Candidate]:
    found: list[Candidate] = []
    taken: list[tuple[int, int]] = []
    for kind, pattern, check in RULES:
        for match in pattern.finditer(text):
            start, end = match.span()
            if any(start < b and a < end for a, b in taken):
                continue
            value = match.group(0).strip()
            if check and not check(value):
                continue
            taken.append((start, end))
            found.append(Candidate(value, kind))
    return found


Detect = Callable[[str], Awaitable[list[Candidate]]]


def strip_plumbing(text: str) -> str:
    if text.startswith("[Jammy file delivery:"):
        return text.partition("\n\n")[2]
    return text


async def screen(shield: Shield, text: str, detect: Detect | None = None) -> tuple[list[Candidate], str | None]:
    """The details in `text` that the shield neither hides nor allows yet, at most MAX_SCREENED, and why the local
    detector failed when it did (the rules' finds still count)."""
    # What is already hidden is swapped out first, so only what would still reach the model is looked at.
    text = shield.redact(strip_plumbing(text))
    found = rule_candidates(text)
    error = None
    if detect is not None and text.strip():
        try:
            found += await detect(text)
        except Exception as e:  # noqa: BLE001 - reported on the reply, the rules still apply
            error = f"{type(e).__name__}: {e}"[:300]
    out: list[Candidate] = []
    seen: set[str] = set()
    for c in found:
        value = c.value.strip()
        key = _norm(value)
        if (len(value) < 3 or key in seen or shield.known(value) or "{" in value or "}" in value
                or value in shield.facts):
            continue
        seen.add(key)
        # Part of something already hidden ("Sam" when "Sam Ortiz" is, "Leeds" inside a hidden address): only the whole
        # value would be swapped, so the part is hidden too, without a card, since the user already said it's private.
        parent = next((label for label, v in shield.facts.items() if re.search(
            r"(?<!\w)" + re.escape(key) + r"(?!\w)", _norm(v))), None)
        out.append(Candidate(value, label_base(c.kind), c.source, parent))
    return out[:MAX_SCREENED], error


# OpenAI's Privacy Filter labels (privacy/server.py) and the placeholder names Jammy gives them.
KINDS = {"private_person": "PERSON", "private_address": "ADDRESS", "private_email": "EMAIL", "private_phone": "PHONE",
         "private_url": "URL", "private_date": "DATE", "account_number": "ACCOUNT_NUMBER", "secret": "SECRET"}


def detector_from_env() -> Detect | None:
    """The local detector at PRIVACY_URL (the `privacy` container), or None for the rules alone. It is called directly,
    not through the model proxy: it is a local tagger, not a chat model, and what it reads must not leave the host."""
    url = os.environ.get("PRIVACY_URL", "").strip().rstrip("/")
    if not url:
        return None
    client = httpx.AsyncClient(timeout=httpx.Timeout(60, connect=5))

    async def detect(text: str) -> list[Candidate]:
        try:
            response = await client.post(url + "/detect", json={"text": text})
        except httpx.HTTPError as e:
            raise RuntimeError(f"Jammy can't reach the privacy detector at {url}: {e}") from e
        if response.status_code != 200:
            raise RuntimeError(f"The privacy detector returned {response.status_code}: {response.text[:300]}")
        spans = response.json().get("spans") or []
        return [Candidate(s["text"], KINDS.get(str(s.get("label")), str(s.get("label") or "DETAIL")), "model")
                for s in spans if isinstance(s, dict) and isinstance(s.get("text"), str)]

    return detect


async def detector_health(url: str) -> dict[str, Any]:
    """{"ok": true} when the detector has its model loaded, else {"ok": false, "error": why}."""
    try:
        async with httpx.AsyncClient(timeout=httpx.Timeout(10, connect=5)) as client:
            response = await client.get(url.rstrip("/") + "/healthz")
    except httpx.HTTPError as e:
        return {"ok": False, "error": f"Jammy can't reach it: {e}"}
    if response.status_code == 200:
        return {"ok": True}
    return {"ok": False, "error": response.text.strip()[:300] or f"It returned {response.status_code}."}


Emit = Callable[[str, dict[str, Any]], Awaitable[None]]


async def protect(shield: Shield, text: str, detect: Detect | None, approvals: Any, emit: Emit,
                  ask_user: bool) -> None:
    """Screens the newest user message before a reply starts. Each detail the shield doesn't know yet goes on a card
    (`approval` with `tool: "privacy"`): `hide` (remembered for every chat) or `allow` (remembered as fine to send).
    Without a person watching (`ask_user` false: scheduled jobs, Discord) or when nobody answers, it is hidden for this
    chat only. `privacy.learn` tells the Jammy server what to remember; `privacy` sums it up for the page."""
    found, error = await screen(shield, text, detect)
    hidden: list[str] = []
    for c in found:
        if c.part_of:
            # Kept for this chat: the next chat finds it again and hides it the same way.
            label = shield.hide(c.value, c.part_of + "_PART")
            hidden.append(label)
            await emit("privacy.learn", {"action": "hide", "value": c.value, "label": label, "scope": "chat"})
            continue
        choice = "expired"
        if ask_user:
            choice = await approvals.ask(
                emit, call="privacy-" + uuid4().hex[:12], tool="privacy", label=c.value, kind=c.kind, source=c.source,
                args={}, level=None, reason=f"This looks like a private detail ({c.kind.lower().replace('_', ' ')}) "
                "that Jammy hasn't been told about yet.")
        if choice == "allow" or choice == "approved":
            shield.allow(c.value)
            await emit("privacy.learn", {"action": "allow", "value": c.value})
            continue
        label = shield.hide(c.value, c.kind)
        hidden.append(label)
        scope = "all" if choice == "hide" else "chat"
        await emit("privacy.learn", {"action": "hide", "value": c.value, "label": label, "scope": scope})
    if hidden or error:
        await emit("privacy", {"hidden": hidden, **({"error": error} if error else {})})


# The swap on the wire.

current: contextvars.ContextVar[Shield | None] = contextvars.ContextVar("jammy_privacy_shield", default=None)


class StreamRestorer:
    """Puts real values back into an OpenAI-style SSE stream. A placeholder can be split across chunks, so text that
    might be the start of one is held back until the next chunk says whether it is."""

    def __init__(self, shield: Shield) -> None:
        self.shield = shield
        self.held: dict[tuple, str] = {}
        self.last: dict[str, Any] | None = None

    def _take(self, key: tuple, text: str, escape: bool, final: bool) -> str:
        text = self.held.pop(key, "") + text
        cut = len(text)
        if not final:
            start = text.rfind("{")
            if start != -1 and "}}" not in text[start:] and len(text) - start < HOLD:
                # `{` alone may become `{{`; anything after `{{` may still be a label.
                if text[start - 1:start] == "{":
                    start -= 1
                cut = start
        if cut < len(text):
            self.held[key] = text[cut:]
        return self.shield.restore(text[:cut], escape=escape)

    def _fields(self, delta: dict[str, Any], index: int, final: bool) -> None:
        for name in ("content", "reasoning_content", "reasoning"):
            key = (index, name)
            if isinstance(delta.get(name), str) or (final and key in self.held):
                delta[name] = self._take(key, delta.get(name) or "", False, final)
        for call in delta.get("tool_calls") or []:
            fn = call.get("function") if isinstance(call, dict) else None
            if isinstance(fn, dict):
                key = (index, "tool", call.get("index", 0))
                if isinstance(fn.get("arguments"), str) or (final and key in self.held):
                    fn["arguments"] = self._take(key, fn.get("arguments") or "", True, final)

    def chunk(self, data: dict[str, Any]) -> dict[str, Any]:
        for choice in data.get("choices") or []:
            if not isinstance(choice, dict):
                continue
            delta = choice.get("delta")
            if isinstance(delta, dict):
                self._fields(delta, choice.get("index", 0), final=choice.get("finish_reason") is not None)
        self.last = data
        return data

    def leftover(self) -> dict[str, Any] | None:
        """A last chunk with any text still held back, sent before the stream ends."""
        if not any(self.held.values()):
            return None
        choices: dict[int, dict[str, Any]] = {}
        for key, text in list(self.held.items()):
            delta = choices.setdefault(key[0], {})
            if key[1] == "tool":
                delta.setdefault("tool_calls", []).append({"index": key[2], "function": {"arguments": ""}})
            else:
                delta[key[1]] = ""
        for index, delta in choices.items():
            self._fields(delta, index, final=True)
        base = {k: v for k, v in (self.last or {}).items() if k in ("id", "object", "created", "model")}
        return {**base, "choices": [{"index": i, "delta": d, "finish_reason": None} for i, d in choices.items()]}


async def restore_sse(lines: AsyncIterator[bytes], shield: Shield) -> AsyncIterator[bytes]:
    restorer = StreamRestorer(shield)
    buffer = b""

    def event(block: bytes) -> bytes:
        text = block.decode("utf-8", errors="replace")
        out = []
        for line in text.split("\n"):
            if line.startswith("data:"):
                payload = line[5:].strip()
                if payload == "[DONE]":
                    if (rest := restorer.leftover()) is not None:
                        out.append("data: " + json.dumps(rest, ensure_ascii=False) + "\n\n")
                    out.append(line)
                    continue
                try:
                    data = json.loads(payload)
                except ValueError:
                    out.append(line)
                    continue
                out.append("data: " + json.dumps(restorer.chunk(data), ensure_ascii=False)
                           if isinstance(data, dict) else line)
            else:
                out.append(line)
        return "\n".join(out).encode()

    async for chunk in lines:
        buffer += chunk.replace(b"\r\n", b"\n")
        while b"\n\n" in buffer:
            block, buffer = buffer.split(b"\n\n", 1)
            yield event(block) + b"\n\n"
    if buffer.strip():
        yield event(buffer)
    if (rest := restorer.leftover()) is not None:
        yield ("data: " + json.dumps(rest, ensure_ascii=False) + "\n\n").encode()


async def _raw(response: Any) -> AsyncIterator[bytes]:
    async for chunk in response.stream:
        yield chunk


async def _close(response: Any) -> None:
    close = getattr(response.stream, "aclose", None)
    if close is not None:
        await close()


class _Stream(httpx.AsyncByteStream):
    def __init__(self, source: AsyncIterator[bytes], response: Any) -> None:
        self.source = source
        self.response = response

    async def __aiter__(self) -> AsyncIterator[bytes]:
        async for chunk in self.source:
            yield chunk

    async def aclose(self) -> None:
        await _close(self.response)


class ShieldTransport(httpx.AsyncBaseTransport):
    """Wraps the transport to the model proxy. While a request is served with a shield (`current`), JSON sent to the
    proxy has every fact swapped for its placeholder, and the answer, streamed or not, has them swapped back."""

    def __init__(self, inner: Any = None) -> None:
        self.inner = inner or httpx.AsyncHTTPTransport()

    async def handle_async_request(self, request: Any) -> Any:
        shield = current.get()
        if shield is None or not shield.facts or request.method != "POST":
            return await self.inner.handle_async_request(request)
        body = await request.aread()
        try:
            sent = json.loads(body)
        except ValueError:
            return await self.inner.handle_async_request(request)
        content = json.dumps(shield.redact_json(sent), ensure_ascii=False).encode()
        headers = [(k, v) for k, v in request.headers.multi_items() if k.lower() != "content-length"]
        redacted = httpx.Request(request.method, request.url, headers=headers, content=content,
                                 extensions=request.extensions)
        response = await self.inner.handle_async_request(redacted)
        kind = response.headers.get("content-type", "")
        out_headers = [(k, v) for k, v in response.headers.multi_items()
                       if k.lower() not in ("content-length", "content-encoding")]
        if "text/event-stream" in kind:
            return httpx.Response(response.status_code, headers=out_headers,
                                  stream=_Stream(restore_sse(_raw(response), shield), response),
                                  extensions=response.extensions, request=request)
        try:
            raw = b"".join([chunk async for chunk in _raw(response)])
        finally:
            await _close(response)
        if "json" in kind:
            try:
                raw = json.dumps(shield.restore_json(json.loads(raw)), ensure_ascii=False).encode()
            except ValueError:
                pass
        return httpx.Response(response.status_code, headers=out_headers, content=raw,
                              extensions=response.extensions, request=request)

    async def aclose(self) -> None:
        await self.inner.aclose()

