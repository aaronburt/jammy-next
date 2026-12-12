import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from starlette.testclient import TestClient

from sidecar.agent import build_agent, stream_reply
from sidecar.approvals import Approvals, ToolGate
from sidecar.connections import BadConnection, Broker, Connection, parse_connections
from sidecar.memory import Memory
from sidecar.server import create_app
from tests.test_agent import TOKEN, FakeBackend, frames, scripted
from tests.test_jobs import FakeJammy

HOME = {"slug": "home_assistant", "name": "Home Assistant", "note": "My house.", "methods": ["GET", "POST"],
        "paths": ["/api/"], "approval": "writes"}


class ConnectionCallTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.jammy = FakeJammy()
        self.broker = Broker(self.jammy.url, "s3cret")
        self.dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.dir.name))
        self.approvals = Approvals()

    def tearDown(self):
        self.jammy.close()
        self.dir.cleanup()

    async def run_tools(self, *steps, answer=None, connections=(HOME,)):
        model, seen = scripted(*steps, "Done.")
        found = parse_connections(list(connections))
        agent = build_agent(model, connections=found, broker=self.broker)
        out = []
        async for frame in stream_reply(agent, self.memory, [{"role": "user", "content": "lights"}], connections=found,
                                        make_tool_gate=lambda emit: ToolGate(self.approvals, None, None, emit)):
            out.extend(frames(frame))
            event, data = out[-1] if out else (None, None)
            if event == "approval" and answer:
                self.approvals.decide(data["id"], answer)
        return out, seen

    async def test_a_read_goes_through_the_jammy_server_without_asking(self):
        self.jammy.replies = [(200, {"status": 200, "content_type": "application/json", "body": '[{"entity_id": "light.kitchen"}]', "truncated": False})]
        out, seen = await self.run_tools(("call_connection", {"connection": "home_assistant", "path": "/api/states"}))
        self.assertEqual(self.jammy.seen, [("POST", "/internal/connections/home_assistant/request", "Bearer s3cret",
                                            {"method": "GET", "path": "/api/states", "body": None})])
        result = next(data["output"] for event, data in out if event == "tool.end")
        self.assertEqual(result, 'HTTP 200 (application/json)\n\n[{"entity_id": "light.kitchen"}]')
        start = next(data for event, data in out if event == "tool.start")
        self.assertEqual((start["emoji"], start["label"]), ("🔑", "home_assistant: GET /api/states"))
        self.assertFalse([e for e, _ in out if e == "approval"])
        instructions = seen[0][1].instructions
        self.assertIn("`home_assistant` (Home Assistant: GET/POST under /api/; anything but GET asks the user first): My house.", instructions)
        self.assertIn("call_connection", {tool.name for tool in seen[0][1].function_tools})

    async def test_a_write_asks_first_and_passes_the_cards_id_to_the_server(self):
        self.jammy.replies = [(200, {"status": 200, "content_type": "", "body": "[]", "truncated": False})]
        args = {"connection": "home_assistant", "method": "POST", "path": "/api/services/light/turn_on", "body": {"entity_id": "light.kitchen"}}
        out, _ = await self.run_tools(("call_connection", args), answer="once")
        card = next(data for event, data in out if event == "approval")
        self.assertEqual((card["tool"], card["server"], card["label"]), ("call_connection", "Home Assistant", "POST /api/services/light/turn_on"))
        self.assertEqual(card["args"], {"connection": "home_assistant", "method": "POST", "path": "/api/services/light/turn_on", "body": {"entity_id": "light.kitchen"}})
        self.assertEqual(self.jammy.seen[0][3], {"method": "POST", "path": "/api/services/light/turn_on",
                                                 "body": {"entity_id": "light.kitchen"}, "approval": card["id"]})

    async def test_a_denied_write_never_reaches_the_server(self):
        args = {"connection": "home_assistant", "method": "POST", "path": "/api/services/lock/unlock"}
        out, _ = await self.run_tools(("call_connection", args), answer="deny")
        self.assertEqual(self.jammy.seen, [])
        self.assertIn("The user denied this call", next(data["output"] for event, data in out if event == "tool.end"))

    async def test_a_method_the_connection_doesnt_allow_and_a_server_refusal_come_back_as_text(self):
        self.jammy.replies = [(403, {"error": "Home Assistant only allows paths under /api/."})]
        out, _ = await self.run_tools(
            ("call_connection", {"connection": "home_assistant", "method": "DELETE", "path": "/api/x"}),
            ("call_connection", {"connection": "home_assistant", "path": "/auth/token"}),
        )
        results = [data["output"] for event, data in out if event == "tool.end"]
        self.assertEqual(results, ["Not called. Home Assistant only allows GET, POST.",
                                   "Not called. Home Assistant only allows paths under /api/."])

    async def test_no_connections_means_no_tool_and_no_prompt(self):
        model, seen = scripted("Hi")
        agent = build_agent(model, connections=[], broker=self.broker)
        [f async for f in stream_reply(agent, self.memory, [{"role": "user", "content": "hi"}], connections=[])]
        self.assertNotIn("call_connection", {tool.name for tool in seen[0][1].function_tools})
        self.assertNotIn("call_connection", seen[0][1].instructions)


class ParseTests(unittest.TestCase):
    def test_bad_connections_are_refused(self):
        self.assertEqual(parse_connections(None), [])
        self.assertEqual(parse_connections([HOME])[0], Connection("home_assistant", "Home Assistant", "My house.", ("GET", "POST"), ("/api/",), "writes"))
        for bad in [{**HOME, "slug": "Bad Slug"}, {**HOME, "methods": ["TRACE"]}, {**HOME, "approval": "risky"}, {**HOME, "paths": ["api"]}, "x"]:
            with self.assertRaises(BadConnection):
                parse_connections([bad])
        with self.assertRaises(BadConnection):
            parse_connections([HOME, HOME])

    def test_who_asks(self):
        writes, always, never = (Connection.parse({**HOME, "approval": a}) for a in ("writes", "always", "never"))
        self.assertEqual([writes.needs_approval(m) for m in ("GET", "HEAD", "POST")], [False, False, True])
        self.assertTrue(always.needs_approval("GET"))
        self.assertFalse(never.needs_approval("DELETE"))


class ReplyTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()

    def tearDown(self):
        self.dir.cleanup()

    def tools_for(self, body, env):
        model, seen = scripted("Hi")
        client = TestClient(create_app(FakeBackend(model, Memory(Path(self.dir.name)))))
        with mock.patch.dict(os.environ, env):
            response = client.post("/reply", json=body, headers={"Authorization": f"Bearer {TOKEN}"})
        self.assertEqual(response.status_code, 200, response.text)
        return {tool.name for tool in seen[0][1].function_tools}, seen[0][1].instructions

    def test_a_reply_with_connections_gets_the_tool(self):
        messages = [{"role": "user", "content": "hi"}]
        env = {"JAMMY_URL": "http://jammy:8080", "WORKSPACE_TOKEN": TOKEN}
        tools, instructions = self.tools_for({"messages": messages, "connections": [HOME]}, env)
        self.assertIn("call_connection", tools)
        self.assertIn("home_assistant", instructions)
        tools, instructions = self.tools_for({"messages": messages}, env)
        self.assertNotIn("call_connection", tools)

    def test_a_bad_list_is_a_bad_request(self):
        client = TestClient(create_app(FakeBackend(scripted("Hi")[0], Memory(Path(self.dir.name)))))
        response = client.post("/reply", json={"messages": [{"role": "user", "content": "hi"}], "connections": [{"slug": "X"}]},
                               headers={"Authorization": f"Bearer {TOKEN}"})
        self.assertEqual(response.status_code, 400)
