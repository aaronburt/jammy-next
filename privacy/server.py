"""Jammy's privacy detector: OpenAI's Privacy Filter (https://github.com/openai/privacy-filter, Apache 2.0) behind a
tiny HTTP API, on CPU. Only the workspace reaches it, on the `privacy` network. It only finds spans; the workspace's
privacy shield (workspace/sidecar/privacy.py) decides what to do with them.

    GET  /healthz              200 "ok" once the model is loaded, 503 while it downloads or loads (or why it failed)
    POST /detect {"text": ...} {"spans": [{"label", "start", "end", "text"}]}

The model (about 3 GB) is downloaded from Hugging Face on the first start into OPF_CHECKPOINT's volume.
"""

import asyncio
import os
import sys
import threading
from typing import Any

from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, PlainTextResponse
from starlette.routing import Route

MAX_CHARS = 20_000


class Detector:
    def __init__(self, load: Any = None) -> None:
        self._load = load or self._load_opf
        self.model: Any = None
        self.error: str | None = None
        self.lock = threading.Lock()

    @staticmethod
    def _load_opf() -> Any:
        from opf import OPF  # noqa: PLC0415 - heavy, loaded in the background

        threads = os.environ.get("PRIVACY_THREADS", "").strip()
        if threads.isdigit() and int(threads) > 0:
            import torch  # noqa: PLC0415

            torch.set_num_threads(int(threads))
        model = OPF(device="cpu", output_mode="typed")
        model.redact("Warm-up text for Jammy.")
        return model

    def start(self) -> None:
        def run() -> None:
            try:
                self.model = self._load()
                print("jammy-privacy: model loaded", file=sys.stderr, flush=True)
            except Exception as e:  # noqa: BLE001 - shown on /healthz and to the workspace
                self.error = f"{type(e).__name__}: {e}"[:500]
                print(f"jammy-privacy: the model failed to load: {self.error}", file=sys.stderr, flush=True)

        threading.Thread(target=run, daemon=True).start()

    def detect(self, text: str) -> list[dict[str, Any]]:
        with self.lock:
            result = self.model.redact(text)
        return [{"label": s.label, "start": s.start, "end": s.end, "text": s.text} for s in result.detected_spans]


def create_app(detector: Detector | None = None, start: bool = True) -> Starlette:
    detector = detector or Detector()
    if start:
        detector.start()

    def not_ready() -> PlainTextResponse | None:
        if detector.model is not None:
            return None
        if detector.error:
            return PlainTextResponse(f"The privacy model failed to load: {detector.error}", status_code=503)
        return PlainTextResponse("The privacy model is still loading (the first start downloads about 3 GB).", status_code=503)

    async def healthz(_: Request):
        return not_ready() or PlainTextResponse("ok\n")

    async def detect(request: Request):
        if (waiting := not_ready()) is not None:
            return waiting
        try:
            body = await request.json()
        except ValueError:
            return PlainTextResponse("Send JSON like {\"text\": \"...\"}.", status_code=400)
        text = body.get("text") if isinstance(body, dict) else None
        if not isinstance(text, str):
            return PlainTextResponse("text must be a string", status_code=400)
        spans = await asyncio.to_thread(detector.detect, text[:MAX_CHARS])
        return JSONResponse({"spans": spans, "truncated": len(text) > MAX_CHARS})

    return Starlette(routes=[Route("/healthz", healthz), Route("/detect", detect, methods=["POST"])])


# uvicorn serves `app`. Tests set JAMMY_PRIVACY_NO_APP=1 and build their own with a stand-in model.
app = None if os.environ.get("JAMMY_PRIVACY_NO_APP") == "1" else create_app()
