import asyncio
from datetime import date
import hmac
import os
import sys
from contextlib import asynccontextmanager
from functools import wraps
from hashlib import sha256
from pathlib import Path
from typing import Any
from uuid import uuid4

from openai import APIConnectionError, APIStatusError, AsyncOpenAI, DefaultAsyncHttpxClient
from pydantic_ai.models.openai import OpenAIChatModel, OpenAIChatModelSettings
from pydantic_ai.providers.openai import OpenAIProvider
from pydantic_ai.settings import ModelSettings
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, PlainTextResponse, StreamingResponse
from starlette.routing import Route

from . import agent as agent_module, mcp
from .agent import BadRequest, Deps, build_agent, parse_request, risk_asker, sse, stream_reply
from .approvals import Approvals, ChannelGuard, ShellGate, ToolGate, ask_at, default_mode, reply_mode
from .browser import BrowserMonitor, Camofox
from .compaction import Settings as CompactionSettings
from .secrets import LEAK_INSTRUCTIONS, Vault, parse_scripts, parse_secrets
from .errors import explain
from .jobs import Scheduler
from .digest import DigestRequestError, digest, digest_model_name
from .memory import Memory, MemoryRequestError
from . import privacy
from .risk import TOOL_INSTRUCTIONS, remit
from .effort import Effort
from .router import Router, instructions as routing_instructions, rank
from .shell import ShellJobs
from .web import Web

KEEPALIVE_SECONDS = 10
# The reasoning efforts the page can choose. LiteLLM passes `reasoning_effort` on to the provider, or drops it for a
# model it knows can't reason (`drop_params` in litellm/config.yaml).
EFFORTS = ("low", "medium", "high")


def model_settings(chat_id: object = None, effort: object = None) -> ModelSettings:
    if isinstance(chat_id, str) and 0 < len(chat_id) <= 128 and chat_id.isascii():
        session = sha256(chat_id.encode()).hexdigest()[:32]
    else:
        session = uuid4().hex
    settings = OpenAIChatModelSettings(extra_headers={"x-litellm-session-id": f"ses_{session}"})
    if effort in EFFORTS:
        # Sent as is: the unified `thinking` setting is dropped for models Pydantic AI has no reasoning profile for,
        # which is most names behind the proxy.
        settings["openai_reasoning_effort"] = effort
    return settings


def higher(a: str | None, b: str | None) -> str | None:
    return max((e for e in (a, b) if e in EFFORTS), key=EFFORTS.index, default=None)


def without_effort(settings: ModelSettings) -> ModelSettings:
    """The same settings for a helper call (the risk classifier), which stays quick whatever the reply's effort."""
    return {key: value for key, value in settings.items() if key != "openai_reasoning_effort"}  # type: ignore[return-value]


def setting(name: str) -> str:
    value = os.environ.get(name, "").strip()
    if not value:
        raise SystemExit(f"jammy-workspace: {name} is not set")
    return value


class Backend:
    def __init__(self) -> None:
        self.token = setting("WORKSPACE_TOKEN")
        self.model_name = setting("MODEL_NAME")
        # Every call to the model proxy goes through the privacy shield's transport, which swaps private details for
        # placeholders while a request is served with the shield on (privacy.py).
        self.client = AsyncOpenAI(base_url=setting("MODEL_BASE_URL"), api_key=setting("MODEL_API_KEY"), max_retries=0,
                                  http_client=DefaultAsyncHttpxClient(transport=privacy.ShieldTransport()))
        self.provider = OpenAIProvider(openai_client=self.client)
        self.memory = Memory(Path(os.environ.get("MEMORY_DIR", "/memory")))

    @property
    def risk_model_name(self) -> str:
        return os.environ.get("RISK_MODEL_NAME", "").strip() or self.model_name

    def model(self, name: str | None) -> OpenAIChatModel:
        return OpenAIChatModel(name or self.model_name, provider=self.provider)

    async def models(self) -> list[str]:
        """The model names the proxy offers (its `GET /v1/models`)."""
        page = await self.client.models.list(timeout=15)
        return [model.id for model in page.data]


def create_app(backend: Any = None) -> Starlette:
    backend = backend or Backend()
    jobs = ShellJobs()
    approvals = Approvals()
    monitor = BrowserMonitor.from_env()
    router = Router.from_env()
    detect = privacy.detector_from_env()
    default_mode()

    @asynccontextmanager
    async def lifespan(app):
        watcher = asyncio.create_task(monitor.run()) if monitor else None
        try:
            yield
        finally:
            if watcher:
                watcher.cancel()
            await jobs.close()

    def authorised(request: Request) -> bool:
        sent = request.headers.get("authorization", "")
        return hmac.compare_digest(sent.encode(), f"Bearer {backend.token}".encode())

    def protected(handler):
        @wraps(handler)
        async def checked(request: Request):
            if not authorised(request):
                return PlainTextResponse("unauthorised", status_code=401)
            return await handler(request)

        return checked

    async def read(request: Request) -> dict[str, Any]:
        body = await request.json()
        if not isinstance(body, dict):
            raise BadRequest("the body must be a JSON object")
        return body

    @protected
    async def reply(request: Request):
        try:
            body = await read(request)
            parse_request(body.get("messages"))
            servers = mcp.parse_servers(body.get("mcp_servers"))
            secrets = parse_secrets(body.get("secrets"))
            trusted_scripts = parse_scripts(body.get("trusted_scripts"))
            compaction = CompactionSettings.parse(body.get("compaction"))
        except (BadRequest, ValueError) as e:
            return PlainTextResponse(str(e), status_code=400)
        settings = model_settings(body.get("chat_id"), body.get("reasoning_effort"))
        helper_settings = without_effort(settings)
        # Sent by the Jammy server when PRIVACY_SHIELD is on: the facts to hide and the details allowed (privacy.py).
        shield = privacy.Shield.parse(body.get("privacy"))
        browser = Camofox.from_env(settings["extra_headers"]["x-litellm-session-id"], body.get("output_id"), monitor)
        scheduler = None if body.get("job") is True else Scheduler.from_env()
        # The Jammy server sets `route` on a page chat's first reply when no model was picked; the route it gets back
        # (the `route` event) is kept for the rest of the chat. On later replies it sends the chat's route as `reroute`
        # with the routed model, and the router may move the chat up (see router.py).
        job = body.get("job") is True
        routing = router if body.get("route") is True and not body.get("model") and not job else None
        reroute = body.get("reroute")
        rerouting = (router if router and not routing and isinstance(reroute, dict) and body.get("model") and not job
                     and os.environ.get("REROUTE", "").strip().lower() not in ("off", "0", "false", "no") else None)
        current = reroute.get("route") if rerouting and isinstance(reroute.get("route"), str) else None
        if rerouting and rerouting.settled(current):
            rerouting = None

        # Set by the Jammy server for a reply to a Discord message (never by the page): the risk check is always on
        # (Off counts as Approval there), and memory, the memory folder and the job tools ask a trusted Discord user first.
        discord = body.get("channel") == "discord"
        mode = reply_mode(body.get("shell_risk"))
        if discord and mode == "off":
            mode = "approval"
        level = ask_at() if mode != "off" else None
        # What the user asked for, from their own messages only, so the classifier can judge each call against it.
        request_text = remit(body["messages"], job=body.get("job") is True) if level else ""

        def make_gate(emit):
            if level is None:
                return None
            return ShellGate(approvals, level, risk_asker(backend.model(backend.risk_model_name), helper_settings), emit,
                             unattended=body.get("job") is True, guarded=(str(backend.memory.root),) if discord else (),
                             decide=mode == "auto", request=request_text)

        def make_guard(emit):
            return ChannelGuard(approvals, emit) if discord else None

        def make_tool_gate(emit):
            asker = risk_asker(backend.model(backend.risk_model_name), helper_settings, TOOL_INSTRUCTIONS) if level else None
            leak_check = (risk_asker(backend.model(getattr(backend, "risk_model_name", None)), helper_settings, LEAK_INSTRUCTIONS)
                          if secrets else None)
            return ToolGate(approvals, level, asker, emit, unattended=body.get("job") is True, decide=mode == "auto",
                            request=request_text, leak_check=leak_check)

        async def events():
            queue: asyncio.Queue[str | None] = asyncio.Queue()

            async def produce() -> None:
                try:
                    if shield is not None:
                        # Set in this task, so every model call the reply makes (agent, router, risk check, compaction,
                        # background shell updates) sees it.
                        privacy.current.set(shield)

                        async def emit(event: str, data: dict[str, Any]) -> None:
                            await queue.put(sse(event, **data))

                        _, _, newest = parse_request(body["messages"])
                        text = newest if isinstance(newest, str) else "\n".join(p for p in newest if isinstance(p, str))
                        await privacy.protect(shield, text, detect, approvals, emit, ask_user=not job and not discord)
                    model_name, reply_settings = body.get("model"), settings
                    # `effort_auto`: the person left effort on Auto, so the router's effort is used.
                    auto = body.get("effort_auto") is True
                    if routing or rerouting:
                        chooser = routing or rerouting
                        asker = risk_asker(backend.model(chooser.model), helper_settings, routing_instructions(chooser.routes))
                        decision = await chooser.choose(body["messages"], asker, last=bool(rerouting))
                        route, said = decision.route, {"reason": decision.reason} if decision.reason else {}
                        picked = None
                        if routing:
                            picked = decision.effort if auto else None
                            extra = {"effort": picked} if picked else {}
                            if route:
                                model_name = route.model
                                await queue.put(sse("route", route=route.name, model=route.model, change="first", **said, **extra))
                            else:
                                print(f"jammy-workspace: no route, using MODEL_NAME: {decision.error}", file=sys.stderr)
                                await queue.put(sse("route", route=None, model=backend.model_name, change="first", error=decision.error, **extra))
                        elif route and rank(route.name) > rank(current):
                            # Up only: a stronger or a private route. Effort on Auto never drops with the move.
                            now = settings.get("openai_reasoning_effort")
                            picked = higher(now, decision.effort) if auto else None
                            extra = {"effort": picked} if picked and picked != now else {}
                            model_name = route.model
                            await queue.put(sse("route", route=route.name, model=route.model, change="up", **{"from": current}, **said, **extra))
                        else:
                            # The chat stays where it is. `said` is what the router made of this message.
                            if decision.error:
                                print(f"jammy-workspace: reroute check failed, keeping the chat's model: {decision.error}", file=sys.stderr)
                            stay = {"error": decision.error} if decision.error else {"said": route.name} if route else {}
                            await queue.put(sse("route", route=current, model=model_name, change="stay", **said, **stay))
                        if picked:
                            reply_settings = model_settings(body.get("chat_id"), picked)
                    # The model and effort that answer, after routing (or its fallback to MODEL_NAME): the server
                    # keeps them on the reply as `by`, and the page labels the reply with them.
                    effort = reply_settings.get("openai_reasoning_effort")
                    if answering := model_name or getattr(backend, "model_name", None):
                        await queue.put(sse("model", model=answering, **({"effort": effort} if effort else {})))
                    # With effort on Auto the agent may raise its own effort (effort.py).
                    raising = Effort.for_reply(effort, auto)
                    agent = build_agent(backend.model(model_name), jobs=jobs, browser=browser, scheduler=scheduler,
                                        web=Web.from_env(), effort=raising, secrets=secrets,
                                        vault=Vault.from_env(body.get("output_id")) if secrets else None)
                    async for frame in stream_reply(
                        agent, backend.memory, body["messages"], reply_settings, scheduler is not None, make_gate, servers, make_tool_gate,
                        compaction, channel="discord" if discord else None, make_guard=make_guard, effort=raising,
                        shielded=shield is not None, secrets=secrets, trusted_scripts=trusted_scripts,
                    ):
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

    @protected
    async def approval(request: Request):
        try:
            body = await read(request)
        except (BadRequest, ValueError) as e:
            return PlainTextResponse(str(e), status_code=400)
        if not approvals.decide(str(body.get("id", "")), str(body.get("choice", ""))):
            return PlainTextResponse("There is no open approval request with that ID. It may have been answered or expired.", status_code=404)
        return PlainTextResponse("", status_code=204)

    @protected
    async def complete(request: Request):
        try:
            body = await read(request)
            system, history, prompt = parse_request(body.get("messages"))
        except (BadRequest, ValueError) as e:
            return PlainTextResponse(str(e), status_code=400)
        agent = build_agent(backend.model(body.get("model")), tools=False)
        if (shield := privacy.Shield.parse(body.get("privacy"))) is not None:
            privacy.current.set(shield)
        try:
            result = await agent.run(
                prompt, message_history=history, instructions=system or None,
                deps=Deps(backend.memory), model_settings=model_settings(None, body.get("reasoning_effort")),
            )
        except Exception as e:  # noqa: BLE001
            return JSONResponse({"error": explain(e)}, status_code=502)
        return JSONResponse({"text": result.output})

    @protected
    async def browser(request: Request):
        """Whether Camofox is answering and its recent restarts, for the page's notice."""
        return JSONResponse(monitor.view() if monitor else {"enabled": False})

    async def healthz(_: Request):
        return PlainTextResponse("ok\n")

    @protected
    async def safety(request: Request):
        return JSONResponse({"default": default_mode(), "ask_at": ask_at(), "model": getattr(backend, "risk_model_name", None)})

    @protected
    async def privacy_status(request: Request):
        """Whether the local detector is set up and answering, for Settings -> Privacy shield."""
        url = os.environ.get("PRIVACY_URL", "").strip()
        if not url:
            return JSONResponse({"detector": None})
        return JSONResponse({"detector": url, **(await privacy.detector_health(url))})

    @protected
    async def models(request: Request):
        """The default model, the names the proxy lists and the auto routes (None when off). A proxy error is shown as it came."""
        routed = {"router": router.view()} if router else {}
        try:
            names = await backend.models()
        except APIStatusError as e:
            error = f"The model proxy returned {e.status_code}: {e.response.text[:400]}"
        except APIConnectionError as e:
            error = f"Could not reach the model proxy: {e}"
        except Exception as e:  # noqa: BLE001
            error = explain(e)
        else:
            return JSONResponse({"default": backend.model_name, "models": sorted({n for n in names if n and "*" not in n}), **routed})
        return JSONResponse({"default": backend.model_name, "models": [], "error": error, **routed}, status_code=502)

    @protected
    async def mcp_test(request: Request):
        try:
            server = mcp.McpServer.parse((await read(request)).get("server"))
        except (BadRequest, ValueError) as e:
            return PlainTextResponse(str(e), status_code=400)
        return JSONResponse(await mcp.test(server, agent_module.WORKSPACE))

    @protected
    async def memory_list(request: Request):
        """Every memory for the Memory tab, and the model that reads idle chats for auto-saved memories."""
        return JSONResponse({"memories": backend.memory.entries(), "digest_model": digest_model_name(backend, router)})

    @protected
    async def memory_one(request: Request):
        name = request.path_params["name"]
        try:
            if request.method == "GET":
                return JSONResponse(backend.memory.entry(name))
            if request.method == "DELETE":
                backend.memory.forget(name)
                return PlainTextResponse("", status_code=204)
            body = await read(request)
            description, content = body.get("description"), body.get("content")
            if not isinstance(description, str) or not isinstance(content, str):
                raise BadRequest("description and content are strings")
            backend.memory.save(name, description, content)
            return JSONResponse(backend.memory.entry(name))
        except MemoryRequestError as e:
            return PlainTextResponse(str(e), status_code=404 if "There is no memory" in str(e) else 400)
        except (BadRequest, ValueError) as e:
            return PlainTextResponse(str(e), status_code=400)

    @protected
    async def memory_digest(request: Request):
        """The Jammy server sends a chat that has gone quiet; what is worth keeping is saved to memory (digest.py).
        Answers {"saved": [{name, updated}], "note", "model"}, or {"error", "model"} with 502 when the provider failed."""
        try:
            body = await read(request)
        except (BadRequest, ValueError) as e:
            return PlainTextResponse(str(e), status_code=400)
        name = digest_model_name(backend, router, private=body.get("private") is True)
        if (shield := privacy.Shield.parse(body.get("privacy"))) is not None:
            privacy.current.set(shield)
        try:
            result = await digest(backend.memory, backend.model(name), body, model_settings(body.get("chat_id")),
                                  today=date.today().isoformat())
        except DigestRequestError as e:
            return PlainTextResponse(str(e), status_code=400)
        except Exception as e:  # noqa: BLE001 - shown as it came
            return JSONResponse({"error": explain(e), "model": name}, status_code=502)
        return JSONResponse({**result, "model": name})

    @protected
    async def shell_job(request: Request):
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
        Route("/memory", memory_list),
        Route("/memory/digest", memory_digest, methods=["POST"]),
        Route("/memory/{name}", memory_one, methods=["GET", "PUT", "DELETE"]),
        Route("/shell-jobs/{job_id}", shell_job, methods=["GET", "DELETE"]),
        Route("/safety", safety),
        Route("/privacy", privacy_status),
        Route("/models", models),
        Route("/mcp/test", mcp_test, methods=["POST"]),
        Route("/browser", browser),
        Route("/healthz", healthz),
    ], lifespan=lifespan)
