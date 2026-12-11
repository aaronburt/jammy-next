"""Auto model routing: the router reads a chat's first message and picks a route from ROUTES."""
import asyncio
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from pydantic_ai.messages import ModelResponse, TextPart
from pydantic_ai.models.function import AgentInfo, FunctionModel
from starlette.testclient import TestClient

from sidecar.memory import Memory
from sidecar.router import Route, Router, first_message, instructions, parse_routes, pick, pick_effort, pick_reason, rank
from sidecar.server import create_app

from .test_agent import TOKEN, frames, scripted

AUTH = {"Authorization": f"Bearer {TOKEN}"}
ENV = {"ROUTER_MODEL": "opencode-go/hy4-flash", "ROUTES": "private=opencode-go/glm-5.3, code=opencode-go/kimi-k3.1-pro, general=opencode-go/deepseek-v4.1-flash"}


class RoutingBackend:
    """Each model name gets its own model: the router answers `answer`, every other name replies from a script."""

    token = TOKEN
    model_name = "glm-5"

    def __init__(self, memory, answer="private"):
        self.memory, self.answer, self.asked = memory, answer, []
        self.reply_model, self.seen = scripted("Hello", "Again", "Third")
        self.names = []

    def model(self, name):
        self.names.append(name)
        if name != ENV["ROUTER_MODEL"]:
            return self.reply_model

        async def route(messages, info: AgentInfo):
            self.asked.append((messages, info))
            if isinstance(self.answer, Exception):
                raise self.answer
            return ModelResponse(parts=[TextPart(content=self.answer)])

        return FunctionModel(route)


class ParsingTests(unittest.TestCase):
    def test_routes_are_name_equals_model(self):
        routes = parse_routes(" Private=opencode-go/glm-5.3,code = a/b:c ; bad, =x, y=, general=ds\nprivate=other")
        self.assertEqual(routes, [Route("private", "opencode-go/glm-5.3"), Route("code", "a/b:c"), Route("general", "ds")])
        self.assertEqual(parse_routes(""), [])

    def test_the_router_is_off_without_a_model_or_routes(self):
        with mock.patch.dict(os.environ, {"ROUTER_MODEL": "", "ROUTES": ENV["ROUTES"]}):
            self.assertIsNone(Router.from_env())
        with mock.patch.dict(os.environ, {"ROUTER_MODEL": "hy4", "ROUTES": ""}):
            self.assertIsNone(Router.from_env())
        with mock.patch.dict(os.environ, ENV):
            self.assertEqual([r.name for r in Router.from_env().routes], ["private", "code", "general"])

    def test_the_answer_is_the_first_route_it_names(self):
        routes = parse_routes(ENV["ROUTES"])
        self.assertEqual(pick("code", routes).model, "opencode-go/kimi-k3.1-pro")
        self.assertEqual(pick("Route: Private.", routes).name, "private")
        self.assertIsNone(pick("I can't decide", routes))
        self.assertIsNone(pick("", routes))
        self.assertEqual([pick_effort(a) for a in ("code high", "general, Low.", "hard")], ["high", "low", None])

    def test_the_instructions_list_the_routes_in_order(self):
        text = instructions(parse_routes("private=a, my_work=b, general=c"))
        self.assertLess(text.index("- private: personal"), text.index("- my_work: my work"))
        self.assertLess(text.index("- my_work"), text.index("- general: everything else"))
        self.assertIn("listed first", text)

    def test_the_router_sees_only_the_first_user_message_redacted_and_cut(self):
        messages = [
            {"role": "system", "content": "You are Jammy"},
            {"role": "user", "content": [{"type": "text", "text": "my key is sk-abcdefghijklmnopqrstuvwxyz123456"}, {"type": "image_url", "image_url": {"url": "data:x"}}]},
            {"role": "assistant", "content": "ok"},
            {"role": "user", "content": "later"},
        ]
        text = first_message(messages)
        self.assertTrue(text.startswith("my key is"))
        self.assertNotIn("abcdefghijklmnop", text)
        self.assertNotIn("later", text)
        self.assertEqual(len(first_message([{"role": "user", "content": "x" * 5000}])), 2001)


    def test_the_reason_follows_the_colon_and_doesnt_change_the_route(self):
        routes = parse_routes(ENV["ROUTES"])
        decision = lambda answer: asyncio.run(Router("r", routes).choose([{"role": "user", "content": "hi"}], self.answering(answer)))
        said = decision("general low: asks how to write code for a private diary")
        self.assertEqual((said.route.name, said.effort, said.reason), ("general", "low", "asks how to write code for a private diary"))
        said = decision("code")
        self.assertEqual((said.route.name, said.effort, said.reason), ("code", None, ""))
        self.assertEqual(pick_reason("private high: \"medical records.\"\nmore"), "medical records")
        self.assertEqual(len(pick_reason("general low: " + "x" * 400)), 161)

    @staticmethod
    def answering(answer):
        async def ask(text):
            return answer
        return ask

    def test_routes_rank_general_then_own_then_code_and_hard_then_private(self):
        self.assertEqual([rank(n) for n in (None, "general", "my_work", "code", "hard", "private")], [0, 0, 1, 2, 2, 3])
        router = Router("r", parse_routes(ENV["ROUTES"]))
        self.assertTrue(router.settled("private"))
        self.assertFalse(router.settled("code"))
        self.assertTrue(Router("r", parse_routes("code=a, general=b")).settled("code"))

    def test_a_later_check_reads_the_newest_user_message(self):
        messages = [{"role": "user", "content": "first"}, {"role": "assistant", "content": "ok"}, {"role": "user", "content": "newest"}]
        self.assertEqual(first_message(messages, last=True), "newest")


class ReplyTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.dir.name))
        patch = mock.patch.dict(os.environ, ENV)
        patch.start()
        self.addCleanup(patch.stop)

    def tearDown(self):
        self.dir.cleanup()

    def reply(self, backend, **extra):
        body = {"chat_id": "c1", "reasoning_effort": "high", "messages": [{"role": "user", "content": "my blood test results"}], **extra}
        response = TestClient(create_app(backend)).post("/reply", json=body, headers=AUTH)
        self.assertEqual(response.status_code, 200)
        return frames(response.text)

    def test_the_first_reply_is_routed_and_says_where(self):
        backend = RoutingBackend(self.memory, "private")
        events = self.reply(backend, route=True)
        self.assertEqual(events[0], ("route", {"route": "private", "model": "opencode-go/glm-5.3", "change": "first"}))
        self.assertEqual(events[-1], ("done", {}))
        self.assertIn("opencode-go/glm-5.3", backend.names)
        # The router runs without the reply's reasoning effort (Hy4 flash takes only off or high), and with its own instructions.
        (_, info), = backend.asked
        self.assertNotIn("openai_reasoning_effort", info.model_settings)
        self.assertEqual(backend.seen[0][1].model_settings["openai_reasoning_effort"], "high")
        self.assertIn("my blood test results", str(backend.asked[0][0]))
        self.assertIn("- private:", str(backend.asked[0][0]))

    def test_on_auto_effort_the_router_picks_the_effort(self):
        backend = RoutingBackend(self.memory, "private high")
        events = self.reply(backend, route=True, effort_auto=True, reasoning_effort="medium")
        self.assertEqual(events[0], ("route", {"route": "private", "model": "opencode-go/glm-5.3", "change": "first", "effort": "high"}))
        self.assertEqual(backend.seen[0][1].model_settings["openai_reasoning_effort"], "high")
        # Without an effort from the router, or when the person picked one, the request's effort stays.
        for answer, extra in (("private", {"effort_auto": True}), ("private low", {})):
            backend = RoutingBackend(self.memory, answer)
            events = self.reply(backend, route=True, **extra)
            self.assertNotIn("effort", events[0][1])
            self.assertEqual(backend.seen[0][1].model_settings["openai_reasoning_effort"], "high")

    def test_a_failed_router_falls_back_to_model_name(self):
        for answer in (RuntimeError("provider down"), "dunno"):
            backend = RoutingBackend(self.memory, answer)
            events = self.reply(backend, route=True)
            kind, data = events[0]
            self.assertEqual((kind, data["route"], data["model"]), ("route", None, "glm-5"))
            self.assertTrue(data["error"])
            self.assertEqual(backend.names[-1], None)  # the reply's model: None is MODEL_NAME
            self.assertEqual(events[-1], ("done", {}))

    def test_no_router_call_without_route_with_a_picked_model_or_for_a_job(self):
        for extra in ({}, {"route": True, "model": "kimi-k2"}, {"route": True, "job": True}):
            backend = RoutingBackend(self.memory)
            events = self.reply(backend, **extra)
            self.assertEqual(backend.asked, [], extra)
            self.assertNotIn("route", [kind for kind, _ in events])

    def test_routing_off_ignores_route(self):
        with mock.patch.dict(os.environ, {"ROUTER_MODEL": ""}):
            backend = RoutingBackend(self.memory)
            events = self.reply(backend, route=True)
        self.assertEqual(backend.asked, [])
        self.assertEqual(events[0], ("model", {"model": "glm-5", "effort": "high"}))
        self.assertEqual(events[1][0], "text")

    def later(self, backend, current, **extra):
        """A later reply of a routed chat: the server sends the routed model and the chat's route."""
        messages = [{"role": "user", "content": "hi"}, {"role": "assistant", "content": "Hello"}, {"role": "user", "content": "my blood test results"}]
        return self.reply(backend, messages=messages, model=extra.pop("model", "opencode-go/deepseek-v4.1-flash"), reroute={"route": current}, **extra)

    def test_a_later_message_moves_the_chat_up_but_never_down(self):
        backend = RoutingBackend(self.memory, "private high: blood test results")
        events = self.later(backend, "general", effort_auto=True, reasoning_effort="low")
        self.assertEqual(events[0], ("route", {"route": "private", "model": "opencode-go/glm-5.3", "change": "up", "from": "general",
                                               "reason": "blood test results", "effort": "high"}))
        self.assertIn("my blood test results", str(backend.asked[0][0]))
        self.assertEqual(backend.names[-1], "opencode-go/glm-5.3")
        self.assertEqual(backend.seen[0][1].model_settings["openai_reasoning_effort"], "high")
        # Down (or sideways) stays put, and says what the router made of the message.
        backend = RoutingBackend(self.memory, "general low: a thank-you")
        events = self.later(backend, "code", model="opencode-go/kimi-k3.1-pro", effort_auto=True, reasoning_effort="medium")
        self.assertEqual(events[0], ("route", {"route": "code", "model": "opencode-go/kimi-k3.1-pro", "change": "stay", "reason": "a thank-you", "said": "general"}))
        self.assertEqual(backend.names[-1], "opencode-go/kimi-k3.1-pro")
        self.assertEqual(backend.seen[0][1].model_settings["openai_reasoning_effort"], "medium", "effort never drops")

    def test_a_failed_check_keeps_the_chat_on_its_model(self):
        backend = RoutingBackend(self.memory, RuntimeError("provider down"))
        events = self.later(backend, "general")
        kind, data = events[0]
        self.assertEqual((kind, data["change"], data["route"], data["model"]), ("route", "stay", "general", "opencode-go/deepseek-v4.1-flash"))
        self.assertIn("provider down", data["error"])
        self.assertEqual(events[-1], ("done", {}))

    def test_no_check_on_private_for_a_picked_model_a_job_or_with_reroute_off(self):
        for current, extra in (("private", {}), ("general", {"job": True})):
            backend = RoutingBackend(self.memory, "private")
            events = self.later(backend, current, **extra)
            self.assertEqual(backend.asked, [], extra)
            self.assertNotIn("route", [kind for kind, _ in events])
        with mock.patch.dict(os.environ, {"REROUTE": "off"}):
            backend = RoutingBackend(self.memory, "private")
            self.later(backend, "general")
            self.assertEqual(backend.asked, [])

    def test_every_reply_names_the_model_and_effort_that_answer_it(self):
        # Routed (with the router's effort), the router's fallback to MODEL_NAME, a picked model, a job, and no effort.
        cases = (
            ("private high", {"route": True, "effort_auto": True}, {"model": "opencode-go/glm-5.3", "effort": "high"}),
            (RuntimeError("down"), {"route": True}, {"model": "glm-5", "effort": "high"}),
            ("private", {"model": "kimi-k2", "reasoning_effort": "low"}, {"model": "kimi-k2", "effort": "low"}),
            ("private", {"job": True, "route": True}, {"model": "glm-5", "effort": "high"}),
            ("private", {"reasoning_effort": None}, {"model": "glm-5"}),
        )
        for answer, extra, named in cases:
            events = self.reply(RoutingBackend(self.memory, answer), **extra)
            self.assertEqual([data for kind, data in events if kind == "model"], [named], extra)
            self.assertNotIn("text", [kind for kind, _ in events[:events.index(("model", named))]])


if __name__ == "__main__":
    unittest.main()
