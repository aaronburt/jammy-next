"""The workspace sidecar's HTTP side. Only the jammy container talks to it, with a shared bearer token.

  POST /reply     Jammy's chat request -> server-sent events (the agent's reply, tool lines included)
  POST /approval  the user's answer to an approval card (see approvals.py)
  POST /complete  one-shot completion without tools, for greetings, follow-ups and summaries
  GET  /healthz
"""
import asyncio
import hmac
import os
from contextlib import asynccontextmanager
from hashlib import sha256
from pathlib import Path
from typing import Any
from uuid import uuid4

from openai import AsyncOpenAI
from pydantic_ai.models.openai import OpenAIChatModel
from pydantic_ai.providers.openai import OpenAIProvider
from pydantic_ai.settings import ModelSettings
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, PlainTextResponse, StreamingResponse
from starlette.routing import Route

from .agent import BadRequest, Deps, build_agent, parse_request, risk_asker, stream_reply
from .approvals import Approvals, ShellGate, risk_level
from .browser import Camofox
from .errors import explain
from .jobs import Scheduler
from .memory import Memory
from .shell import ShellJobs

KEEPALIVE_SECONDS = 10


def model_settings(chat_id: object = None) -> ModelSettings:
    if isinstance(chat_id, str) and 0 < len(chat_id) <= 128 and chat_id.isascii():
        session = sha256(chat_id.encode()).hexdigest()[:32]
    else:
        session = uuid4().hex
    return ModelSettings(extra_headers={"x-litellm-session-id": f"ses_{session}"})


def setting(name: str) -> str:
    value = os.environ.get(name, "").strip()
    if not value:
        raise SystemExit(f"jammy-workspace: {name} is not set")
    return value


class Backend:
    """The model endpoint: an OpenAI-compatible URL, normally the LiteLLM proxy container, which is what lets any provider
    be used (MODEL_BASE_URL, MODEL_API_KEY and MODEL_NAME)."""

    def __init__(self) -> None:
        self.token = setting("WORKSPACE_TOKEN")
        self.model_name = setting("MODEL_NAME")
        # No automatic retries: a rate limit or other provider error is shown as it comes.
        client = AsyncOpenAI(base_url=setting("MODEL_BASE_URL"), api_key=setting("MODEL_API_KEY"), max_retries=0)
        self.provider = OpenAIProvider(openai_client=client)
        self.memory = Memory(Path(os.environ.get("MEMORY_DIR", "/memory")))

    @property
    def risk_model_name(self) -> str:
        """The model that rates shell commands (RISK_MODEL_NAME), the chat model's name when not set."""
        return os.environ.get("RISK_MODEL_NAME", "").strip() or self.model_name

    def model(self, name: str | None) -> OpenAIChatModel:
        return OpenAIChatModel(name or self.model_name, provider=self.provider)


def create_app(backend: Any = None) -> Starlette:
    backend = backend or Backend()
    jobs = ShellJobs()
    approvals = Approvals()
    risk_level()  # refuse to start on a bad SHELL_RISK

    @asynccontextmanager
    async def lifespan(app):
        try:
            yield
        finally:
            await jobs.close()

    def authorised(request: Request) -> bool:
        sent = request.headers.get("authorization", "")
        return hmac.compare_digest(sent.encode(), f"Bearer {backend.token}".encode())

    async def read(request: Request) -> dict[str, Any]:
        body = await request.json()
        if not isinstance(body, dict):
            raise BadRequest("the body must be a JSON object")
        return body

    async def reply(request: Request):
        if not authorised(request):
            return PlainTextResponse("unauthorised", status_code=401)
        try:
            body = await read(request)
            parse_request(body.get("messages"))
        except (BadRequest, ValueError) as e:
            return PlainTextResponse(str(e), status_code=400)
        settings = model_settings(body.get("chat_id"))
        browser = Camofox.from_env(settings["extra_headers"]["x-litellm-session-id"], body.get("output_id"))
        # A scheduled job can't schedule more jobs.
        scheduler = None if body.get("job") is True else Scheduler.from_env()
        agent = build_agent(backend.model(body.get("model")), jobs=jobs, browser=browser, scheduler=scheduler)

        def make_gate(emit):
            level = risk_level()
            if level is None:
                return None
            return ShellGate(approvals, level, risk_asker(backend.model(backend.risk_model_name), settings), emit,
                             unattended=body.get("job") is True)

        async def events():
            # A producer task feeds a queue so keepalives can go out while a long command runs. When the browser's
            # reply is stopped, jammy closes this connection, this generator is cancelled, and so is the run.
            queue: asyncio.Queue[str | None] = asyncio.Queue()

            async def produce() -> None:
                try:
                    async for frame in stream_reply(agent, backend.memory, body["messages"], settings, scheduler is not None, make_gate):
                        await queue.put(frame)
                finally:
                    await queue.put(None)

            task = asyncio.create_task(produce())
            try:
                while True:
                    try:
                        frame = await asyncio.wait_for(queue.get(), KEEPALIVE_SECONDS)
                    except asyncio.TimeoutError:
                        yield ": keepalive\n\n"
                        continue
                    if frame is None:
                        break
                    yield frame
            finally:
                task.cancel()

        return StreamingResponse(events(), media_type="text/event-stream", headers={"Cache-Control": "no-cache", "X-Accel-Buffering": "no"})

    async def approval(request: Request):
        if not authorised(request):
            return PlainTextResponse("unauthorised", status_code=401)
        try:
            body = await read(request)
        except (BadRequest, ValueError) as e:
            return PlainTextResponse(str(e), status_code=400)
        if not approvals.decide(str(body.get("id", "")), str(body.get("choice", ""))):
            return PlainTextResponse("There is no open approval request with that ID. It may have been answered or expired.", status_code=404)
        return PlainTextResponse("", status_code=204)

    async def complete(request: Request):
        if not authorised(request):
            return PlainTextResponse("unauthorised", status_code=401)
        try:
            body = await read(request)
            system, history, prompt = parse_request(body.get("messages"))
        except (BadRequest, ValueError) as e:
            return PlainTextResponse(str(e), status_code=400)
        agent = build_agent(backend.model(body.get("model")), tools=False)
        try:
            result = await agent.run(
                prompt, message_history=history, instructions=system or None,
                deps=Deps(backend.memory), model_settings=model_settings(),
            )
        except Exception as e:  # noqa: BLE001
            return JSONResponse({"error": explain(e)}, status_code=502)
        return JSONResponse({"text": result.output})

    async def healthz(_: Request):
        return PlainTextResponse("ok\n")

    async def shell_job(request: Request):
        if not authorised(request):
            return PlainTextResponse("unauthorised", status_code=401)
        job = jobs.jobs.get(request.path_params["job_id"])
        if job is None:
            return PlainTextResponse("unknown shell job", status_code=404)
        if request.method == "DELETE":
            job.cancel()
        return JSONResponse(job.view())

    return Starlette(routes=[
        Route("/reply", reply, methods=["POST"]),
        Route("/approval", approval, methods=["POST"]),
        Route("/complete", complete, methods=["POST"]),
        Route("/shell-jobs/{job_id}", shell_job, methods=["GET", "DELETE"]),
        Route("/healthz", healthz),
    ], lifespan=lifespan)


def app_from_env() -> Starlette:
    return create_app()
