import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from pydantic_ai import ModelHTTPError
from pydantic_ai.messages import ModelRequest, ToolReturnPart
from starlette.testclient import TestClient

from sidecar import agent as agent_module, mcp
from sidecar.agent import build_agent, stream_reply
from sidecar.approvals import Approvals, ToolGate
from sidecar.mcp import BadServer, McpServer, parse_servers
from sidecar.memory import Memory
from sidecar.risk import classify_tool
from sidecar.server import create_app

from .test_agent import TOKEN, FakeBackend, frames, scripted

DEMO = Path(__file__).with_name("mcp_demo_server.py")


def demo(**overrides) -> McpServer:
    data = {"slug": "demo", "name": "Demo", "transport": "stdio", "command": f"{sys.executable} {DEMO}"}
    return McpServer.parse({**data, **overrides})


class ParseTests(unittest.TestCase):
    def test_a_server_needs_a_valid_slug_transport_and_target(self):
        self.assertEqual(demo().prefix, "mcp_demo_")
        http = McpServer.parse({"slug": "ha", "transport": "http", "url": "https://ha.example/mcp", "headers": {"Authorization": "Bearer x"}})
        self.assertEqual((http.name, http.headers, http.approval), ("ha", {"Authorization": "Bearer x"}, "risky"))
        for bad in [
            {"slug": "Bad Slug", "transport": "http", "url": "https://a.example"},
            {"slug": "ok", "transport": "ftp", "url": "https://a.example"},
            {"slug": "ok", "transport": "http", "url": "file:///etc/passwd"},
            {"slug": "ok", "transport": "stdio", "command": "  "},
            {"slug": "ok", "transport": "stdio", "command": "npx 'unclosed"},
            {"slug": "ok", "transport": "http", "url": "https://a.example", "headers": {"X": "a\nb"}},
            {"slug": "ok", "transport": "stdio", "command": "x", "env": {"1BAD": "v"}},
            {"slug": "ok", "transport": "http", "url": "https://a.example", "approval": "sometimes"},
            "not an object",
        ]:
            with self.assertRaises(BadServer, msg=bad):
                McpServer.parse(bad)

    def test_the_list_is_optional_bounded_and_has_unique_slugs(self):
        self.assertEqual(parse_servers(None), [])
        with self.assertRaises(BadServer):
            parse_servers([demo().__dict__ | {"disabled_tools": []}] * 2)
        with self.assertRaises(BadServer):
            parse_servers({"demo": {}})

    def test_names_a_provider_would_refuse_are_not_offered(self):
        server = demo()
        self.assertTrue(server.usable("add"))
        self.assertFalse(server.usable("x" * 70))
        self.assertFalse(server.usable("has space"))


class ConnectionTests(unittest.IsolatedAsyncioTestCase):
    async def test_a_test_lists_the_tools_with_read_only_and_usable_flags(self):
        result = await mcp.test(demo(), tempfile.gettempdir())
        self.assertTrue(result["ok"], result)
        tools = {t["name"]: t for t in result["tools"]}
        self.assertEqual(set(tools), {"add", "lookup", "read_env", "x" * 70})
        self.assertEqual(tools["add"]["description"], "Add two numbers.")
        self.assertTrue(tools["lookup"]["read_only"])
        self.assertFalse(tools["add"]["read_only"])
        self.assertFalse(tools["x" * 70]["usable"])
        self.assertEqual(result["server"]["name"], "demo")

    async def test_a_missing_command_is_a_clear_error(self):
        result = await mcp.test(demo(command="/nonexistent/mcp-server --flag"), tempfile.gettempdir())
        self.assertFalse(result["ok"])
        self.assertIn("/nonexistent/mcp-server", result["error"])

    async def test_an_unreachable_url_is_a_clear_error(self):
        server = McpServer.parse({"slug": "gone", "transport": "http", "url": "http://127.0.0.1:9/mcp"})
        result = await mcp.test(server, tempfile.gettempdir())
        self.assertFalse(result["ok"])
        self.assertTrue(result["error"])


def answering(approvals, choice):
    def respond(parsed):
        for event, data in parsed:
            if event == "approval" and choice:
                assert approvals.decide(data["id"], choice)

    return respond


class ReplyTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.dir.name))
        self.work = tempfile.TemporaryDirectory()
        self._workspace = agent_module.WORKSPACE
        agent_module.WORKSPACE = self.work.name
        self.approvals = Approvals(timeout=5)

    def tearDown(self):
        agent_module.WORKSPACE = self._workspace
        self.dir.cleanup()
        self.work.cleanup()

    async def run_reply(self, steps, servers, ask_at=None, ask=None, choice=None, unattended=False, decide=False):
        model, seen = scripted(*steps)
        gate = lambda emit: ToolGate(self.approvals, ask_at, ask, emit, unattended=unattended, decide=decide)  # noqa: E731
        out = []
        async for raw in stream_reply(
            build_agent(model), self.memory, [{"role": "user", "content": "go"}], mcp_servers=servers, make_tool_gate=gate,
        ):
            parsed = frames(raw)
            out += parsed
            answering(self.approvals, choice)(parsed)
        return out, seen

    @staticmethod
    def returned(seen, step=1):
        return [p for m in seen[step][0] if isinstance(m, ModelRequest) for p in m.parts if isinstance(p, ToolReturnPart)]

    async def test_a_server_tool_is_called_and_shown_as_a_plug_card(self):
        out, seen = await self.run_reply([("mcp_demo_add", {"a": 2, "b": 3}), "It is 5."], [demo()])
        start = next(d for e, d in out if e == "tool.start")
        self.assertEqual((start["tool"], start["emoji"], start["label"], start["args"]), ("mcp_demo_add", "🔌", "2, 3", {"a": 2, "b": 3}))
        end = next(d for e, d in out if e == "tool.end")
        self.assertEqual((end["ok"], end["output"]), (True, "5"))
        offered = sorted(t.name for t in seen[0][1].function_tools if t.name.startswith("mcp_"))
        self.assertEqual(offered, ["mcp_demo_add", "mcp_demo_lookup", "mcp_demo_read_env"], "the over-long name is left out")
        self.assertIn("Demo (mcp_demo_*)", seen[0][1].instructions)
        self.assertNotIn("risk", [e for e, _ in out], "with the check off a risky-policy server isn't rated")
        self.assertEqual(out[-1], ("done", {}))

    async def test_switched_off_tools_are_not_offered(self):
        _, seen = await self.run_reply(["Fine."], [demo(disabled_tools=["add", "read_env"])])
        self.assertEqual([t.name for t in seen[0][1].function_tools if t.name.startswith("mcp_")], ["mcp_demo_lookup"])

    async def test_a_stdio_server_gets_its_env_but_not_the_workspace_secrets(self):
        steps = [("mcp_demo_read_env", {"name": "WORKSPACE_TOKEN"}), ("mcp_demo_read_env", {"name": "DEMO_KEY"}), "Done."]
        with mock.patch.dict(os.environ, {"WORKSPACE_TOKEN": "sidecar-secret"}):
            out, _ = await self.run_reply(steps, [demo(env={"DEMO_KEY": "for-the-server"})])
        self.assertEqual([d["output"] for e, d in out if e == "tool.end"], ["<unset>", "for-the-server"])

    async def test_a_server_that_fails_to_start_is_one_failed_card_and_the_reply_carries_on(self):
        broken = demo(slug="broken", name="Broken", command="/nonexistent/server")
        out, seen = await self.run_reply([("mcp_demo_lookup", {"name": "x"}), "Done without Broken."], [broken, demo()])
        cards = [(e, d) for e, d in out if e in ("tool.start", "tool.end")]
        self.assertEqual(cards[0][1]["tool"], "mcp_broken")
        self.assertEqual(cards[0][1]["label"], "connect to Broken")
        self.assertFalse(cards[1][1]["ok"])
        self.assertIn("couldn't connect to the MCP server Broken", cards[1][1]["output"])
        self.assertEqual(cards[3][1]["output"], "found x", "the working server still answers")
        self.assertIn("Broken couldn't be reached", seen[0][1].instructions)
        self.assertEqual(out[-1], ("done", {}))

    async def test_always_asks_even_with_the_check_off_and_a_denial_stops_the_call(self):
        out, seen = await self.run_reply([("mcp_demo_add", {"a": 1, "b": 1}), "OK."], [demo(approval="always")], choice="deny")
        approval = next(d for e, d in out if e == "approval")
        self.assertEqual((approval["tool"], approval["server"], approval["label"], approval["level"]), ("mcp_demo_add", "Demo", "add", None))
        self.assertEqual(approval["args"], {"a": 1, "b": 1})
        self.assertIn("ask before every call", approval["reason"])
        end = next(d for e, d in out if e == "tool.end")
        self.assertFalse(end["ok"])
        self.assertIn("denied", self.returned(seen)[0].content)
        self.assertEqual(self.approvals.open, {})

    async def test_approving_runs_the_call(self):
        out, _ = await self.run_reply([("mcp_demo_add", {"a": 1, "b": 1}), "OK."], [demo(approval="always")], choice="once")
        end = next(d for e, d in out if e == "tool.end")
        self.assertEqual((end["ok"], end["output"]), (True, "2"))

    async def test_with_the_check_on_read_only_tools_pass_and_risky_ones_ask(self):
        asked = []

        async def high(prompt):
            asked.append(json.loads(prompt))
            return '{"level": "high", "reason": "it changes things"}'

        steps = [("mcp_demo_lookup", {"name": "x"}), ("mcp_demo_add", {"a": 1, "b": 2}), "Done."]
        out, _ = await self.run_reply(steps, [demo()], ask_at="high", ask=high, choice="once")
        risks = [d for e, d in out if e == "risk"]
        self.assertEqual([(r["level"], r["source"], r["ask"]) for r in risks], [("low", "rules", False), ("high", "model", True)])
        self.assertEqual(len(asked), 1, "the read-only tool needs no model call")
        self.assertEqual((asked[0]["server"], asked[0]["tool"], asked[0]["description"]), ("Demo", "add", "Add two numbers."))
        self.assertEqual([e for e, _ in out].count("approval"), 1)
        self.assertEqual([d["output"] for e, d in out if e == "tool.end"], ["found x", "3"])

    async def test_auto_blocks_a_risky_call_without_asking_but_always_still_asks(self):
        async def high(prompt):
            return '{"level": "high", "reason": "it changes things", "safer": "Ask the user to add them."}'

        steps = [("mcp_demo_lookup", {"name": "x"}), ("mcp_demo_add", {"a": 1, "b": 2}), "Done."]
        out, seen = await self.run_reply(steps, [demo()], ask_at="high", ask=high, decide=True)
        self.assertNotIn("approval", [e for e, _ in out])
        self.assertEqual([d["decision"] for e, d in out if e == "risk"], ["allowed", "blocked"])
        ends = [d["output"] for e, d in out if e == "tool.end"]
        self.assertEqual(ends[0], "found x")
        self.assertIn("Not called.", ends[1])
        self.assertIn("Safer: Ask the user to add them.", ends[1])
        out, _ = await self.run_reply([("mcp_demo_add", {"a": 1, "b": 2}), "Done."], [demo(approval="always")], ask_at="high", ask=high, decide=True, choice="once")
        self.assertEqual([e for e, _ in out].count("approval"), 1)
        self.assertEqual([d["output"] for e, d in out if e == "tool.end"], ["3"])

    async def test_never_trusts_the_server_even_with_the_check_on(self):
        async def broken(prompt):
            raise AssertionError("not asked")

        out, _ = await self.run_reply([("mcp_demo_add", {"a": 1, "b": 2}), "Done."], [demo(approval="never")], ask_at="high", ask=broken)
        self.assertFalse({"risk", "approval"} & {e for e, _ in out})

    async def test_an_unattended_job_asks_and_an_unanswered_call_is_left_out(self):
        self.approvals = Approvals(timeout=5, unattended_timeout=0.05)
        out, _ = await self.run_reply([("mcp_demo_add", {"a": 1, "b": 2}), "Skipped."], [demo(approval="always")], unattended=True)
        self.assertTrue(next(d for e, d in out if e == "approval")["unattended"])
        end = next(d for e, d in out if e == "tool.end")
        self.assertFalse(end["ok"])
        self.assertIn("Nobody answered", end["output"])
        self.assertIn("say in your report", end["output"])


class ClassifierTests(unittest.IsolatedAsyncioTestCase):
    async def test_failures_are_held_and_secrets_are_blanked(self):
        async def broken(prompt):
            raise ModelHTTPError(503, "risk-model", "provider down")

        risk = await classify_tool("HA", "unlock", "", {}, False, broken)
        self.assertTrue(risk.failed)
        self.assertIn("provider down", risk.reason)
        seen = []

        async def low(prompt):
            seen.append(prompt)
            return '{"level": "low", "reason": "fine"}'

        await classify_tool("Mail", "send", "Send mail", {"token": "abcdefghijklmnop", "to": "a@b.example"}, False, low)
        self.assertNotIn("abcdefghijklmnop", seen[0])
        self.assertIn("a@b.example", seen[0])
        self.assertTrue((await classify_tool("HA", "x", "", {}, False, None)).failed)


class ServerTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self._workspace = agent_module.WORKSPACE
        agent_module.WORKSPACE = self.dir.name
        model, _ = scripted("Hello")
        self.client = TestClient(create_app(FakeBackend(model, Memory(Path(self.dir.name)))))
        self.auth = {"Authorization": f"Bearer {TOKEN}"}

    def tearDown(self):
        agent_module.WORKSPACE = self._workspace
        self.dir.cleanup()

    def test_the_test_route_connects_and_needs_the_token(self):
        body = {"server": {"slug": "demo", "transport": "stdio", "command": f"{sys.executable} {DEMO}"}}
        self.assertEqual(self.client.post("/mcp/test", json=body).status_code, 401)
        response = self.client.post("/mcp/test", json=body, headers=self.auth)
        self.assertEqual(response.status_code, 200)
        self.assertTrue(response.json()["ok"])
        self.assertEqual(self.client.post("/mcp/test", json={"server": {"slug": "x"}}, headers=self.auth).status_code, 400)

    def test_a_reply_with_a_bad_server_list_is_a_400(self):
        body = {"messages": [{"role": "user", "content": "hi"}], "mcp_servers": [{"slug": "BAD"}]}
        self.assertEqual(self.client.post("/reply", json=body, headers=self.auth).status_code, 400)
