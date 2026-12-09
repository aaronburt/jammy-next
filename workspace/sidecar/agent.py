import base64
import json
import os
from dataclasses import dataclass
from typing import Any, AsyncIterator

from pydantic_ai import (
    Agent, BinaryContent, FunctionToolCallEvent, FunctionToolResultEvent, ImageUrl, ModelAPIError, ModelHTTPError,
    ModelRequest, ModelResponse, PartDeltaEvent, PartStartEvent, RunContext, TextPart, TextPartDelta,
    ThinkingPart, ThinkingPartDelta, UserPromptPart,
)
from pydantic_ai.exceptions import ModelRetry
from pydantic_ai.usage import UsageLimits

from . import shell as shell_runner
from .memory import Memory, MemoryRequestError

WORKSPACE = os.environ.get("WORKSPACE_DIR", "/workspace")
MAX_MODEL_REQUESTS = 60

WORKSPACE_PROMPT = """You work inside a long-lived Ubuntu workspace container, as the user `agent` with passwordless sudo.
- Use the `shell` tool to run bash commands. Your working directory is {workspace}. Install whatever you need with apt, pip or npm (use sudo for apt). The only things your shell can reach are this container and the internet.
- Run one command at a time, prefer commands that finish, and read the output before the next step. Long jobs need a higher timeout_seconds. Commands cannot ask questions: pass -y and similar flags.
- Say briefly what you are doing. If a command fails, say so plainly and try the next sensible thing.
- Memory is a folder of notes that survives across chats. Save durable facts with `remember`: who the user is, their preferences, decisions, project details, how a task is done here. Update a memory instead of making a near-duplicate, and `forget` ones that are wrong. Never store passwords, keys or other secrets. Do not save what only matters for this chat.
- When the user attaches a file that is large or not text, the message names the path where it is saved (under /uploads, read-only). Open it with the shell: `unzip -l`, `file`, `pdftotext` and so on, after installing what you need. Copy it before changing it.
- Open a memory with `recall` when its line in the index below looks relevant to the request.

{memory_index}"""


@dataclass
class Deps:
    memory: Memory


def build_agent(model: Any, tools: bool = True) -> Agent[Deps, str]:
    agent: Agent[Deps, str] = Agent(model, deps_type=Deps, retries=2)
    if not tools:
        return agent

    @agent.tool
    async def shell(ctx: RunContext[Deps], command: str, timeout_seconds: int = 120) -> str:
        """Run a bash command in the workspace and return its combined output and exit status.

        Args:
            command: The bash command to run.
            timeout_seconds: Kill the command after this many seconds (default 120, at most 900).
        """
        return await shell_runner.run(command, timeout_seconds, WORKSPACE)

    @agent.tool
    async def remember(ctx: RunContext[Deps], name: str, description: str, content: str) -> str:
        """Save or update a memory that lasts across chats.

        Args:
            name: Lowercase letters, digits and dashes, e.g. 'user-preferences'. An existing name is overwritten.
            description: One line saying when this memory is worth reading. It appears in the memory index.
            content: The memory itself, in Markdown.
        """
        try:
            return ctx.deps.memory.save(name, description, content)
        except MemoryRequestError as e:
            raise ModelRetry(str(e)) from e

    @agent.tool
    async def recall(ctx: RunContext[Deps], name: str) -> str:
        """Read one memory listed in the memory index.

        Args:
            name: The memory's name from the index.
        """
        try:
            return ctx.deps.memory.read(name)
        except MemoryRequestError as e:
            raise ModelRetry(str(e)) from e

    @agent.tool
    async def forget(ctx: RunContext[Deps], name: str) -> str:
        """Delete a memory that is wrong or no longer needed.

        Args:
            name: The memory's name from the index.
        """
        try:
            return ctx.deps.memory.forget(name)
        except MemoryRequestError as e:
            raise ModelRetry(str(e)) from e

    return agent


# --- Jammy's chat request -> Pydantic AI messages -------------------------------------------------------------------

class BadRequest(ValueError):
    pass


def _content(content: Any) -> list[Any] | str:
    """Chat message content (a string, or text and image parts) as user content."""
    if isinstance(content, str):
        return content
    if not isinstance(content, list):
        raise BadRequest("message content must be a string or a list of parts")
    out: list[Any] = []
    for part in content:
        if part.get("type") == "text":
            out.append(str(part.get("text", "")))
        elif part.get("type") == "image_url":
            url = str((part.get("image_url") or {}).get("url", ""))
            if url.startswith("data:") and ";base64," in url:
                header, data = url[5:].split(";base64,", 1)
                out.append(BinaryContent(data=base64.b64decode(data), media_type=header or "image/png"))
            elif url:
                out.append(ImageUrl(url=url))
    return out


def parse_request(messages: Any) -> tuple[str, list[Any], list[Any] | str]:
    """Split messages into (system text, history, the final user prompt)."""
    if not isinstance(messages, list) or not messages:
        raise BadRequest("messages must be a non-empty list")
    system: list[str] = []
    history: list[Any] = []
    for m in messages:
        role, content = m.get("role"), m.get("content", "")
        if role == "system":
            system.append(content if isinstance(content, str) else "".join(p.get("text", "") for p in content))
        elif role == "user":
            history.append(ModelRequest(parts=[UserPromptPart(content=_content(content))]))
        elif role == "assistant":
            text = content if isinstance(content, str) else "".join(p.get("text", "") for p in content)
            if text:
                history.append(ModelResponse(parts=[TextPart(content=text)]))
    if not history or not isinstance(history[-1], ModelRequest):
        raise BadRequest("the last message must be from the user")
    prompt = history.pop().parts[0].content
    return "\n\n".join(s for s in system if s.strip()), history, prompt


# --- the run as an event stream -------------------------------------------------------------------------------------

def sse(event: str, **data: Any) -> str:
    return f"event: {event}\ndata: {json.dumps(data, ensure_ascii=False)}\n\n"


def explain(error: Exception) -> str:
    """Provider errors are shown as they come: the status and the body the provider sent."""
    if isinstance(error, ModelHTTPError):
        body = error.body if isinstance(error.body, str) else json.dumps(error.body, ensure_ascii=False)
        return f"The model provider returned {error.status_code}: {body}"
    if isinstance(error, ModelAPIError):
        return f"Could not reach the model provider: {error.message}"
    return f"{type(error).__name__}: {error}"


def tool_label(name: str, args: dict[str, Any]) -> str:
    if name == "shell":
        text = str(args.get("command", ""))
    else:
        text = str(args.get("name", ""))
    return " ".join(text.replace("`", "'").split())[:160]


TOOL_EMOJI = {"shell": "💻", "remember": "🧠", "recall": "🧠", "forget": "🧠"}


async def stream_reply(agent: Agent[Deps, str], memory: Memory, messages: Any) -> AsyncIterator[str]:
    system, history, prompt = parse_request(messages)
    instructions = (system + "\n\n" if system else "") + WORKSPACE_PROMPT.format(workspace=WORKSPACE, memory_index=memory.index())
    try:
        async with agent.run_stream_events(
            prompt, message_history=history, instructions=instructions, deps=Deps(memory),
            usage_limits=UsageLimits(request_limit=MAX_MODEL_REQUESTS),
        ) as events:
            async for event in events:
                if isinstance(event, PartStartEvent):
                    if isinstance(event.part, TextPart) and event.part.content:
                        yield sse("text", delta=event.part.content)
                    elif isinstance(event.part, ThinkingPart) and event.part.content:
                        yield sse("reasoning", delta=event.part.content)
                elif isinstance(event, PartDeltaEvent):
                    if isinstance(event.delta, TextPartDelta) and event.delta.content_delta:
                        yield sse("text", delta=event.delta.content_delta)
                    elif isinstance(event.delta, ThinkingPartDelta) and event.delta.content_delta:
                        yield sse("reasoning", delta=event.delta.content_delta)
                elif isinstance(event, FunctionToolCallEvent):
                    part = event.part
                    args = part.args_as_dict()
                    yield sse("tool.start", id=part.tool_call_id, tool=part.tool_name,
                              emoji=TOOL_EMOJI.get(part.tool_name, "🔧"), label=tool_label(part.tool_name, args), args=args)
                elif isinstance(event, FunctionToolResultEvent):
                    part = event.part
                    output = part.model_response_str(wrap_if_error=False)
                    ok = part.outcome == "success" and (part.tool_name != "shell" or output.endswith("[exit status 0]"))
                    encoded = output.encode()
                    limit = 16 * 1024
                    yield sse("tool.end", id=event.tool_call_id, ok=ok,
                              output=encoded[:limit].decode(errors="ignore"), truncated=len(encoded) > limit)
    except Exception as error:
        yield sse("error", message=explain(error))
        return
    yield sse("done")
