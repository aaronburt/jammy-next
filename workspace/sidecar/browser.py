import asyncio
import logging
import os
import re
import time
from collections import OrderedDict, deque
from datetime import datetime, timezone
from functools import cached_property
from pathlib import Path
from typing import Literal
from urllib.parse import urlsplit
from uuid import uuid4

from pydantic_ai import BinaryContent
from pydantic_ai.exceptions import ModelRetry, ToolFailed


TAB_ID = re.compile(r"[A-Za-z0-9_-]{1,128}")
ELEMENT_REF = re.compile(r"e[0-9]+")
OUTPUT_ID = re.compile(r"[a-f0-9]{32}")
ADAPTER = "/opt/camofox/node_modules/.bin/camofox-browser-mcp"
TABS_GONE = "Every open browser tab was closed, so open the pages again with browser_open."

log = logging.getLogger(__name__)


def clock(ms: int) -> str:
    return datetime.fromtimestamp(ms / 1000, timezone.utc).strftime("%H:%M UTC")


class BrowserMonitor:
    """Polls Camofox's `/jammy/status` (browser/plugins/jammy) to notice restarts, which close every tab.

    The Camofox container's watchdog restarts it when it hangs; this is how the agent and the page hear about it.
    `generation` goes up with each restart, so a chat that used the browser before can be told its tabs are gone.
    """

    def __init__(self, url: str, key: str, every: float = 15.0) -> None:
        self.url = url.rstrip("/")
        self.key = key
        self.every = every
        self.boot: str | None = None
        self.restarts = 0
        self.down_since: int | None = None
        self.checked = False
        self.generation = 0
        self.events: deque[dict] = deque(maxlen=20)
        self.seen: OrderedDict[str, int] = OrderedDict()

    @classmethod
    def from_env(cls) -> "BrowserMonitor | None":
        url = os.environ.get("CAMOFOX_BASE_URL")
        key = os.environ.get("CAMOFOX_ACCESS_KEY")
        return cls(url, key) if url and key else None

    def record(self, at: int, text: str) -> None:
        self.generation += 1
        self.events.append({"at": at, "text": text})
        log.warning("browser restarted: %s", text)

    def observe(self, status: dict | None, now: int | None = None) -> None:
        """Takes one `/jammy/status` answer, or None when Camofox did not answer."""
        now = now or int(time.time() * 1000)
        self.checked = True
        if not isinstance(status, dict) or not isinstance(status.get("boot"), str):
            self.down_since = self.down_since or now
            return
        restarts = [r for r in status.get("restarts") or [] if isinstance(r, dict)]
        if self.boot is not None and status["boot"] != self.boot:
            previous = status.get("previous") if isinstance(status.get("previous"), dict) else {}
            reason = str(previous.get("reason") or "The Camofox container restarted.")
            started = status.get("startedAt")
            self.record(started if isinstance(started, int) else now, reason)
        elif self.boot is not None:
            for restart in restarts[self.restarts:]:
                at = restart.get("at") if isinstance(restart.get("at"), int) else now
                self.record(at, f"Camofox restarted its browser ({str(restart.get('reason', 'unknown'))[:200]}).")
        self.boot, self.restarts, self.down_since = status["boot"], len(restarts), None

    async def check(self, client) -> None:
        try:
            response = await client.get(self.url + "/jammy/status", headers={"Authorization": f"Bearer {self.key}"})
            status = response.json() if response.status_code == 200 else None
        except Exception:  # noqa: BLE001  any failure means Camofox did not answer
            status = None
        self.observe(status)

    async def run(self) -> None:
        import httpx2 as httpx

        async with httpx.AsyncClient(timeout=10) as client:
            while True:
                await self.check(client)
                await asyncio.sleep(self.every)

    def view(self) -> dict:
        state = "unknown" if not self.checked else "down" if self.down_since else "ok"
        return {"enabled": True, "state": state, "down_since": self.down_since, "events": list(self.events)}

    def note_for(self, session_id: str) -> str | None:
        """What to tell a chat whose earlier tabs a restart closed since its last browser call; None otherwise."""
        last = self.seen.pop(session_id, None)
        self.seen[session_id] = self.generation
        while len(self.seen) > 1000:
            self.seen.popitem(last=False)
        if last is None or last == self.generation or not self.events:
            return None
        event = self.events[-1]
        return f"Note: the browser restarted at {clock(event['at'])} since this chat last used it. {event['text']} {TABS_GONE}"

    def unavailable(self) -> str:
        if self.down_since:
            return (f"Camofox has not answered since {clock(self.down_since)}. Its watchdog restarts it after about 90 "
                    "seconds, which closes every tab. The chat can continue without a browser.")
        return "Camofox is unavailable. The chat can continue without a browser."


def web_url(url: str) -> str:
    try:
        target = urlsplit(url)
        host = (target.hostname or "").rstrip(".").lower()
        valid = (
            target.scheme in ("http", "https")
            and "." in host
            and not host.endswith((".localhost", ".local", ".internal", ".lan"))
            and not host.rsplit(".", 1)[-1].isdigit()
            and target.username is None
            and target.password is None
            and target.port in (None, 80, 443)
            and not any(c.isspace() or c == "\\" or ord(c) < 32 for c in url)
        )
    except ValueError:
        valid = False
    if not valid:
        raise ModelRetry("Use an HTTP or HTTPS URL with a public hostname.")
    return url


class Camofox:
    def __init__(self, url: str, key: str, session_id: str, output_id: object, monitor: BrowserMonitor | None = None) -> None:
        self.monitor = monitor
        self.url = url
        self.key = key
        self.session_id = session_id
        self.scratch_dir: Path | None = Path("/tmp/screenshots")
        self.output_dir = Path("/files") / output_id if isinstance(output_id, str) and OUTPUT_ID.fullmatch(output_id) else None

    @classmethod
    def from_env(cls, session_id: str, output_id: object, monitor: BrowserMonitor | None = None) -> "Camofox | None":
        url = os.environ.get("CAMOFOX_BASE_URL")
        key = os.environ.get("CAMOFOX_ACCESS_KEY")
        return cls(url, key, session_id, output_id, monitor) if url and key else None

    @cached_property
    def client(self):
        from fastmcp.client.transports import StdioTransport
        from pydantic_ai.mcp import MCPToolset

        transport = StdioTransport(
            command=ADAPTER, args=[], keep_alive=False,
            env={
                "PATH": os.defpath + ":/usr/local/bin",
                "CAMOFOX_BASE_URL": self.url,
                "CAMOFOX_ACCESS_KEY": self.key,
                "CAMOFOX_USER_ID": "jammy-" + self.session_id,
            },
        )
        return MCPToolset(transport, id="camofox", init_timeout=5, read_timeout=30, tool_error_behavior="failed")

    async def call(self, action: str, **args):
        tab_id = args.get("tabId")
        if tab_id is not None and not TAB_ID.fullmatch(tab_id):
            raise ModelRetry("Use a tab ID returned by the browser.")
        note = self.monitor.note_for(self.session_id) if self.monitor else None
        try:
            result = await self.client.direct_call_tool("camofox_" + action, args)
        except ToolFailed as error:
            if note:
                raise ToolFailed(f"{note}\n\n{error}") from error
            raise
        except Exception as error:
            message = self.monitor.unavailable() if self.monitor else "Camofox is unavailable. The chat can continue without a browser."
            raise ToolFailed(f"{note}\n\n{message}" if note else message) from error
        if note is None:
            return result
        if isinstance(result, str):
            return f"{note}\n\n{result}"
        return [note, *result] if isinstance(result, list) else [note, result]

    async def render(self, url: str) -> tuple[str, str]:
        """Load a page in a throwaway tab, the way a person's browser would (JavaScript, cookies, consent dialogs), and
        return its final URL and rendered HTML. read_page falls back to this when a plain fetch is blocked or finds no
        text."""
        def payload(result):
            # A restart note comes first in a list; the JSON answer is the last part.
            return result[-1] if isinstance(result, list) and result else result

        opened = payload(await self.call("create_tab", url=web_url(url)))
        tab_id = opened.get("tabId") if isinstance(opened, dict) else None
        if not isinstance(tab_id, str):
            raise ToolFailed("The browser didn't open a tab.")
        try:
            try:
                await self.call("wait", tabId=tab_id, timeout=8000, waitForNetwork=True, dismissConsent=True)
            except ToolFailed:
                pass  # A page that never goes quiet can still be read.
            result = payload(await self.call(
                "evaluate", tabId=tab_id,
                expression="({url: location.href, html: document.documentElement.outerHTML.slice(0, 4000000)})"))
        finally:
            try:
                await self.call("close_tab", tabId=tab_id)
            except Exception:
                log.debug("couldn't close render tab %s", tab_id)
        page = result.get("result") if isinstance(result, dict) else None
        if not isinstance(page, dict) or not isinstance(page.get("html"), str):
            raise ToolFailed("The browser didn't return the page.")
        final = page.get("url") if isinstance(page.get("url"), str) else url
        return final, page["html"]

    def register(self, agent) -> None:
        @agent.tool_plain
        async def browser_open(url: str):
            """Open a requested public web page in this chat's browser. Returns a tab ID."""
            return await self.call("create_tab", url=web_url(url))

        @agent.tool_plain
        async def browser_navigate(tab_id: str, url: str):
            """Navigate an existing browser tab to a requested public web page."""
            return await self.call("navigate", tabId=tab_id, url=web_url(url))

        @agent.tool_plain
        async def browser_read(tab_id: str, offset: int = 0):
            """Read the page's accessibility snapshot and element references. Use nextOffset to continue."""
            result = await self.call("snapshot", tabId=tab_id, offset=max(0, offset))
            if isinstance(result, list):
                return next((part for part in result if isinstance(part, (dict, str))), "")
            return result

        @agent.tool_plain
        async def browser_click(tab_id: str, ref: str, role: Literal["link", "button"] = "link"):
            """Click a link or button by its reference. Set role to the control's role in the latest page snapshot."""
            if not ELEMENT_REF.fullmatch(ref):
                raise ModelRetry("Use an element reference such as e1 from the latest page snapshot.")
            return await self.call("click", tabId=tab_id, ref=ref, expected_role=role)

        @agent.tool_plain
        async def browser_tabs():
            """List open browser tabs in this chat."""
            return await self.call("list_tabs")

        @agent.tool_plain
        async def browser_close(tab_id: str):
            """Close a browser tab in this chat."""
            return await self.call("close_tab", tabId=tab_id)

        @agent.tool_plain
        async def browser_screenshot(tab_id: str, deliver: bool = False):
            """Take a screenshot of the browser viewport. It is attached to the reply as a downloadable PNG only when
            deliver is true; otherwise it is kept in the workspace and not shown to the user."""
            directory = self.output_dir if deliver else self.scratch_dir
            if directory is None:
                raise ToolFailed("Screenshot downloads require Jammy's generated-file folder.")
            result = await self.call("screenshot", tabId=tab_id)
            note = ""
            if isinstance(result, list) and len(result) == 2 and isinstance(result[0], str):
                note, result = result[0] + "\n\n", result[1]
            if not isinstance(result, BinaryContent) or result.media_type != "image/png" or len(result.data) > 8 * 1024 * 1024:
                raise ToolFailed("Camofox did not return a supported screenshot.")
            directory.mkdir(parents=True, exist_ok=True)
            name = "screenshot-" + uuid4().hex[:8] + ".png"
            with (directory / name).open("xb") as file:
                file.write(result.data)
            if deliver:
                return f"{note}Saved {name}. Jammy will attach it to this reply."
            return f"{note}Saved {directory / name}. It is not attached to the reply; call again with deliver=true to attach one."
