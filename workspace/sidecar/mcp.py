"""MCP servers the user added in the page's MCP tab.

The Jammy server keeps the list (with any secret headers and environment variables) and sends the enabled servers with
every reply as `mcp_servers`. Each one becomes a Pydantic AI MCP toolset for that reply only: an HTTP or SSE server is
reached from this container, and a stdio server runs here as a command, as the `agent` user in the workspace. Tool
names are prefixed `mcp_<server>_`, so two servers can't collide with each other or with Jammy's own tools.
"""

import asyncio
import re
import shlex
from contextlib import AsyncExitStack
from dataclasses import dataclass, field
from typing import Any
from urllib.parse import urlsplit

from pydantic_ai.exceptions import ToolFailed
from pydantic_ai.toolsets import WrapperToolset

from .shell import command_env

SLUG = re.compile(r"[a-z][a-z0-9_]{0,23}")
TOOL_NAME = re.compile(r"[A-Za-z0-9_-]{1,64}")
ENV_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]{0,63}")
HEADER_NAME = re.compile(r"[!#$%&'*+.^_`|~0-9A-Za-z-]{1,64}")
TRANSPORTS = ("http", "sse", "stdio")
POLICIES = ("risky", "always", "never")
# How long a server may take to connect. A stdio server started with npx or uvx may download itself the first time.
CONNECT_SECONDS = {"http": 15, "sse": 15, "stdio": 45}
TEST_SECONDS = {"http": 20, "sse": 20, "stdio": 120}
MAX_SERVERS = 20


class BadServer(ValueError):
    pass


def _text(data: dict[str, Any], key: str, limit: int) -> str:
    value = data.get(key, "")
    if not isinstance(value, str) or len(value) > limit:
        raise BadServer(f"{key} must be text of at most {limit} characters")
    return value.strip()


def _pairs(data: dict[str, Any], key: str, pattern: re.Pattern[str]) -> dict[str, str]:
    value = data.get(key) or {}
    if not isinstance(value, dict) or len(value) > 32:
        raise BadServer(f"{key} must be an object of at most 32 entries")
    out = {}
    for name, item in value.items():
        if not isinstance(name, str) or not pattern.fullmatch(name):
            raise BadServer(f"{name!r} isn't a valid name in {key}")
        if not isinstance(item, str) or len(item) > 8192 or any(c in item for c in "\r\n\0"):
            raise BadServer(f"the value of {name} in {key} must be one line of text")
        out[name] = item
    return out


@dataclass(frozen=True)
class McpServer:
    slug: str
    name: str
    transport: str
    url: str = ""
    headers: dict[str, str] = field(default_factory=dict)
    command: str = ""
    env: dict[str, str] = field(default_factory=dict)
    approval: str = "risky"
    disabled_tools: frozenset[str] = frozenset()

    @classmethod
    def parse(cls, data: Any) -> "McpServer":
        if not isinstance(data, dict):
            raise BadServer("each MCP server must be an object")
        slug = _text(data, "slug", 24)
        if not SLUG.fullmatch(slug):
            raise BadServer("slug must be lowercase letters, digits and underscores, starting with a letter")
        transport = data.get("transport")
        if transport not in TRANSPORTS:
            raise BadServer("transport must be http, sse or stdio")
        approval = data.get("approval", "risky")
        if approval not in POLICIES:
            raise BadServer("approval must be risky, always or never")
        disabled = data.get("disabled_tools") or []
        if not isinstance(disabled, list) or not all(isinstance(name, str) for name in disabled):
            raise BadServer("disabled_tools must be a list of tool names")
        server = cls(
            slug=slug, name=_text(data, "name", 80) or slug, transport=transport, url=_text(data, "url", 2000),
            headers=_pairs(data, "headers", HEADER_NAME), command=_text(data, "command", 4000),
            env=_pairs(data, "env", ENV_NAME), approval=approval, disabled_tools=frozenset(disabled),
        )
        if transport == "stdio":
            try:
                words = shlex.split(server.command)
            except ValueError as error:
                raise BadServer(f"the command can't be read: {error}") from error
            if not words:
                raise BadServer("a stdio server needs a command")
        elif urlsplit(server.url).scheme not in ("http", "https") or not urlsplit(server.url).hostname:
            raise BadServer("an HTTP or SSE server needs an http:// or https:// URL")
        return server

    @property
    def prefix(self) -> str:
        return f"mcp_{self.slug}_"

    def usable(self, tool: str) -> bool:
        """Whether a tool can be offered to the model at all: provider APIs take names of 1-64 letters, digits, _ and -."""
        return bool(TOOL_NAME.fullmatch(self.prefix + tool))

    def toolset(self, cwd: str, timeout: float | None = None):
        from fastmcp.client.transports import SSETransport, StdioTransport, StreamableHttpTransport
        from pydantic_ai.mcp import MCPToolset

        if self.transport == "stdio":
            words = shlex.split(self.command)
            # The workspace's own secrets (WORKSPACE_TOKEN, MODEL_API_KEY and so on) are left out, as for the shell.
            transport = StdioTransport(
                command=words[0], args=words[1:], env={**command_env(), **self.env}, cwd=cwd, keep_alive=False,
            )
        elif self.transport == "sse":
            transport = SSETransport(self.url, headers=self.headers or None)
        else:
            transport = StreamableHttpTransport(self.url, headers=self.headers or None)
        return MCPToolset(
            transport, id="mcp_" + self.slug, init_timeout=timeout or CONNECT_SECONDS[self.transport], read_timeout=300,
            tool_error_behavior="failed",
        )


def parse_servers(value: Any) -> list[McpServer]:
    if value is None:
        return []
    if not isinstance(value, list) or len(value) > MAX_SERVERS:
        raise BadServer(f"mcp_servers must be a list of at most {MAX_SERVERS} servers")
    servers = [McpServer.parse(item) for item in value]
    if len({s.slug for s in servers}) != len(servers):
        raise BadServer("two MCP servers have the same slug")
    return servers


def describe_error(error: BaseException) -> str:
    """The innermost useful message: connection failures often arrive wrapped in exception groups."""
    while isinstance(error, BaseExceptionGroup) and error.exceptions:
        error = error.exceptions[0]
    if isinstance(error, (TimeoutError, asyncio.TimeoutError)):
        return "it didn't answer in time"
    if isinstance(error, FileNotFoundError):
        return f"the command wasn't found ({error.filename or error})"
    text = " ".join(str(error).split())
    return f"{type(error).__name__}: {text}"[:600] if text else type(error).__name__


def read_only(tool_def) -> bool:
    annotations = (tool_def.metadata or {}).get("annotations") or {}
    return annotations.get("readOnlyHint") is True


@dataclass
class GatedToolset(WrapperToolset):
    """One server's tools as the agent sees them, with each call checked by the reply's `ToolGate` first."""

    server: McpServer = None  # type: ignore[assignment]

    async def call_tool(self, name, tool_args, ctx, tool):
        gate = getattr(ctx.deps, "tool_gate", None)
        if gate is not None:
            original = name[len(self.server.prefix):] if name.startswith(self.server.prefix) else name
            refusal = await gate.check(
                ctx.tool_call_id, self.server.approval, self.server.name, original, name, tool.tool_def.description or "",
                tool_args, read_only(tool.tool_def),
            )
            if refusal:
                raise ToolFailed(refusal)
        return await super().call_tool(name, tool_args, ctx, tool)


def gated(server: McpServer, toolset) -> GatedToolset:
    keep = lambda ctx, tool_def: tool_def.name not in server.disabled_tools and server.usable(tool_def.name)  # noqa: E731
    return GatedToolset(toolset.filtered(keep).prefixed(server.prefix.rstrip("_")), server=server)


async def connect(stack: AsyncExitStack, server: McpServer, cwd: str, timeout: float | None = None):
    """Connect for the rest of the reply and list the tools. Raises when the server can't be used."""
    toolset = server.toolset(cwd, timeout)
    async with asyncio.timeout((timeout or CONNECT_SECONDS[server.transport]) + 5):
        await stack.enter_async_context(toolset)
        tools = await toolset.list_tools()
    return toolset, tools


async def test(server: McpServer, cwd: str) -> dict[str, Any]:
    """Connect once and list the server's tools for the MCP tab."""
    try:
        async with AsyncExitStack() as stack:
            toolset, tools = await connect(stack, server, cwd, TEST_SECONDS[server.transport])
            info = getattr(toolset, "_server_info", None)
    except Exception as error:  # noqa: BLE001 - whatever went wrong is shown to the user
        return {"ok": False, "error": describe_error(error)}
    listed = []
    for tool in tools[:500]:
        annotations = tool.annotations
        listed.append({
            "name": tool.name,
            "description": " ".join((tool.description or "").split())[:400],
            "read_only": bool(annotations and annotations.read_only_hint),
            "usable": server.usable(tool.name),
        })
    return {
        "ok": True, "tools": listed,
        "server": {"name": getattr(info, "name", None), "version": getattr(info, "version", None)} if info else None,
    }
