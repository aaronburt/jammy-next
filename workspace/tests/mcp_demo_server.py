"""A tiny stdio MCP server for the sidecar's tests."""
import os

from mcp.server.mcpserver import MCPServer
from mcp.types import ToolAnnotations

app = MCPServer("demo")


@app.tool()
def add(a: int, b: int) -> int:
    """Add two numbers."""
    return a + b


@app.tool(annotations=ToolAnnotations(readOnlyHint=True))
def lookup(name: str) -> str:
    """Look up a thing by name."""
    return "found " + name


@app.tool()
def read_env(name: str) -> str:
    """Read an environment variable."""
    return os.environ.get(name, "<unset>")


@app.tool(name="x" * 70)
def long_name() -> str:
    """A tool whose name is too long to offer to a model."""
    return "never"


if __name__ == "__main__":
    app.run()
