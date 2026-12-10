import os
import re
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
    def __init__(self, url: str, key: str, session_id: str, output_id: object) -> None:
        self.url = url
        self.key = key
        self.session_id = session_id
        self.scratch_dir: Path | None = Path("/tmp/screenshots")
        self.output_dir = Path("/files") / output_id if isinstance(output_id, str) and OUTPUT_ID.fullmatch(output_id) else None

    @classmethod
    def from_env(cls, session_id: str, output_id: object) -> "Camofox | None":
        url = os.environ.get("CAMOFOX_BASE_URL")
        key = os.environ.get("CAMOFOX_ACCESS_KEY")
        return cls(url, key, session_id, output_id) if url and key else None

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
        try:
            return await self.client.direct_call_tool("camofox_" + action, args)
        except ToolFailed:
            raise
        except Exception as error:
            raise ToolFailed("Camofox is unavailable. The chat can continue without a browser.") from error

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
            if not isinstance(result, BinaryContent) or result.media_type != "image/png" or len(result.data) > 8 * 1024 * 1024:
                raise ToolFailed("Camofox did not return a supported screenshot.")
            directory.mkdir(parents=True, exist_ok=True)
            name = "screenshot-" + uuid4().hex[:8] + ".png"
            with (directory / name).open("xb") as file:
                file.write(result.data)
            if deliver:
                return f"Saved {name}. Jammy will attach it to this reply."
            return f"Saved {directory / name}. It is not attached to the reply; call again with deliver=true to attach one."
