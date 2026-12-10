"""The model picker's list and the reasoning effort a reply asks for (P4, P5)."""
import json
import tempfile
import unittest
from pathlib import Path

import httpx2 as httpx
from openai import AsyncOpenAI
from pydantic_ai.models.openai import OpenAIChatModel
from pydantic_ai.providers.openai import OpenAIProvider
from starlette.testclient import TestClient

from sidecar.memory import Memory
from sidecar.server import create_app, model_settings, without_effort

from .test_agent import TOKEN, FakeBackend, scripted

AUTH = {"Authorization": f"Bearer {TOKEN}"}


def proxy(handler):
    """An OpenAI client whose requests go to `handler` instead of the LiteLLM proxy."""
    return AsyncOpenAI(base_url="http://llm:4000/v1", api_key="k", max_retries=0, http_client=httpx.AsyncClient(transport=httpx.MockTransport(handler)))


def chat_completion(request: httpx.Request) -> httpx.Response:
    body = json.loads(request.content)
    return httpx.Response(200, json={
        "id": "x", "object": "chat.completion", "created": 1, "model": body["model"],
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    })


class ProxyBackend(FakeBackend):
    """The real OpenAI model and client, talking to a fake proxy."""

    model_name = "glm-5"

    def __init__(self, handler, memory):
        self.client = proxy(handler)
        super().__init__(None, memory)

    def model(self, name):
        return OpenAIChatModel(name or self.model_name, provider=OpenAIProvider(openai_client=self.client))

    async def models(self):
        page = await self.client.models.list()
        return [model.id for model in page.data]


class EffortTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.dir.name))

    def tearDown(self):
        self.dir.cleanup()

    def test_only_the_efforts_the_page_offers_are_sent(self):
        for effort in ("low", "medium", "high"):
            self.assertEqual(model_settings("c", effort)["openai_reasoning_effort"], effort)
        for effort in (None, "ultra", "", 3):
            self.assertNotIn("openai_reasoning_effort", model_settings("c", effort))
        helper = without_effort(model_settings("c", "high"))
        self.assertNotIn("openai_reasoning_effort", helper)
        self.assertEqual(helper["extra_headers"], model_settings("c")["extra_headers"])

    def test_the_outgoing_model_request_carries_the_effort_for_each_level(self):
        sent = []

        def handler(request):
            sent.append(json.loads(request.content))
            return chat_completion(request)

        client = TestClient(create_app(ProxyBackend(handler, self.memory)))
        for effort in ("low", "medium", "high", None):
            body = {"messages": [{"role": "user", "content": "hi"}], "model": "kimi-k2"}
            if effort:
                body["reasoning_effort"] = effort
            response = client.post("/complete", json=body, headers=AUTH)
            self.assertEqual(response.json(), {"text": "OK"})
        self.assertEqual([s.get("reasoning_effort") for s in sent], ["low", "medium", "high", None])
        self.assertEqual({s["model"] for s in sent}, {"kimi-k2"})

    def test_a_reply_runs_with_the_effort(self):
        model, seen = scripted("Hello")
        client = TestClient(create_app(FakeBackend(model, self.memory)))
        body = {"chat_id": "c1", "reasoning_effort": "high", "messages": [{"role": "user", "content": "hi"}]}
        self.assertEqual(client.post("/reply", json=body, headers=AUTH).status_code, 200)
        self.assertEqual(seen[0][1].model_settings["openai_reasoning_effort"], "high")


class ModelListTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.dir.name))

    def tearDown(self):
        self.dir.cleanup()

    def test_the_list_is_the_proxys_models_without_wildcards(self):
        def handler(request):
            self.assertEqual(request.url.path, "/v1/models")
            data = [{"id": name, "object": "model", "created": 1, "owned_by": "x"} for name in ("kimi-k2", "*", "glm-5", "opencode-go/*", "glm-5")]
            return httpx.Response(200, json={"object": "list", "data": data})

        client = TestClient(create_app(ProxyBackend(handler, self.memory)))
        self.assertEqual(client.get("/models").status_code, 401)
        response = client.get("/models", headers=AUTH)
        self.assertEqual(response.json(), {"default": "glm-5", "models": ["glm-5", "kimi-k2"]})

    def test_a_proxy_error_is_shown_as_it_came(self):
        client = TestClient(create_app(ProxyBackend(lambda request: httpx.Response(401, json={"error": "bad key"}), self.memory)))
        response = client.get("/models", headers=AUTH)
        self.assertEqual(response.status_code, 502)
        self.assertEqual(response.json()["default"], "glm-5")
        self.assertEqual(response.json()["models"], [])
        self.assertIn("401", response.json()["error"])
        self.assertIn("bad key", response.json()["error"])


if __name__ == "__main__":
    unittest.main()
