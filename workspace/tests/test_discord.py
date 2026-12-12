"""The rules for replies to Discord messages: memory and job tools ask first, the memory index is hidden, and the
shell risk check is always on."""

import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from starlette.testclient import TestClient

from sidecar import agent as agent_module
from sidecar.agent import build_agent, stream_reply
from sidecar.approvals import Approvals, ChannelGuard, ShellGate
from sidecar.memory import Memory
from sidecar import server as server_module
from sidecar.server import create_app

from .test_agent import TOKEN, FakeBackend, frames, scripted


async def low(prompt):
    return '{"level": "low", "reason": "reads a file"}'


class DiscordRuleTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.dir.name))
        self.memory.save("home-network", "Aaron's router and NAS details", "The NAS is at 10.0.0.5.")
        self.work = tempfile.TemporaryDirectory()
        self._workspace = agent_module.WORKSPACE
        agent_module.WORKSPACE = self.work.name
        self.approvals = Approvals(timeout=5)

    def tearDown(self):
        agent_module.WORKSPACE = self._workspace
        self.dir.cleanup()
        self.work.cleanup()

    async def run_reply(self, steps, choice=None, channel="discord", gate=None):
        model, seen = scripted(*steps)
        guard = (lambda emit: ChannelGuard(self.approvals, emit)) if channel else None  # noqa: E731
        out = []
        async for raw in stream_reply(
            build_agent(model), self.memory, [{"role": "user", "content": "go"}], channel=channel, make_guard=guard,
            make_gate=gate,
        ):
            parsed = frames(raw)
            out += parsed
            for event, data in parsed:
                if event == "approval" and choice:
                    self.assertTrue(self.approvals.decide(data["id"], choice))
        return out, seen

    async def test_reading_a_memory_waits_for_approval_and_a_denial_keeps_it_unread(self):
        out, seen = await self.run_reply([("recall", {"name": "home-network"}), "Okay."], choice="deny")
        approval = next(d for e, d in out if e == "approval")
        self.assertEqual((approval["tool"], approval["label"], approval["level"]), ("recall", "home-network", None))
        self.assertIn("can't read Jammy's memory", approval["reason"])
        end = next(d for e, d in out if e == "tool.end")
        self.assertNotIn("10.0.0.5", end["output"])
        self.assertIn("denied", end["output"])
        self.assertNotIn("10.0.0.5", str(seen[1][0]))
        self.assertEqual(out[-1], ("done", {}))

    async def test_an_approved_recall_reads_the_memory(self):
        out, _ = await self.run_reply([("recall", {"name": "home-network"}), "Okay."], choice="once")
        self.assertIn("10.0.0.5", next(d for e, d in out if e == "tool.end")["output"])
        self.assertEqual(next(d for e, d in out if e == "approval.resolved")["choice"], "approved")

    async def test_remember_and_forget_ask_too(self):
        out, _ = await self.run_reply([("forget", {"name": "home-network"}), "Okay."], choice="deny")
        self.assertEqual(next(d for e, d in out if e == "approval")["tool"], "forget")
        self.assertIn("home-network", self.memory.index())
        out, _ = await self.run_reply([("remember", {"name": "x", "description": "d", "content": "c"}), "Okay."], choice="deny")
        self.assertEqual(next(d for e, d in out if e == "approval")["tool"], "remember")
        self.assertNotIn("- x", self.memory.index())

    async def test_the_memory_index_is_left_out_of_a_discord_prompt_only(self):
        _, seen = await self.run_reply(["Hi."])
        instructions = seen[0][1].instructions
        self.assertNotIn("home-network", instructions)
        self.assertIn("This conversation is happening in Discord", instructions)
        self.assertIn("No follow-ups in Discord", instructions)
        _, seen = await self.run_reply(["Hi."], channel=None)
        self.assertIn("home-network", seen[0][1].instructions)
        self.assertNotIn("Discord", seen[0][1].instructions)

    async def test_the_page_never_asks_before_memory_tools(self):
        out, _ = await self.run_reply([("recall", {"name": "home-network"}), "Okay."], channel=None)
        self.assertNotIn("approval", [e for e, _ in out])
        self.assertIn("10.0.0.5", next(d for e, d in out if e == "tool.end")["output"])

    async def test_a_low_risk_command_that_touches_the_memory_folder_still_asks(self):
        memory_dir = str(self.memory.root)
        gate = lambda emit: ShellGate(self.approvals, "high", low, emit, guarded=(memory_dir,))  # noqa: E731
        out, _ = await self.run_reply([("shell", {"command": f"cat {memory_dir}/home-network.md"}), "Okay."], choice="deny", gate=gate)
        approval = next(d for e, d in out if e == "approval")
        self.assertEqual(approval["tool"], "shell")
        self.assertIn("memory folder", approval["reason"])
        self.assertNotIn("10.0.0.5", next(d for e, d in out if e == "tool.end")["output"])
        out, _ = await self.run_reply([("shell", {"command": "bash -c 'echo fine'"}), "Okay."], gate=gate)
        self.assertNotIn("approval", [e for e, _ in out])


    async def test_in_auto_a_command_that_touches_the_memory_folder_is_blocked_without_asking(self):
        memory_dir = str(self.memory.root)
        gate = lambda emit: ShellGate(self.approvals, "high", low, emit, guarded=(memory_dir,), decide=True)  # noqa: E731
        out, _ = await self.run_reply([("shell", {"command": f"cat {memory_dir}/home-network.md"}), "Okay."], gate=gate)
        self.assertNotIn("approval", [e for e, _ in out])
        end = next(d for e, d in out if e == "tool.end")
        self.assertNotIn("10.0.0.5", end["output"])
        self.assertIn("recall tool", end["output"])


class DiscordServerTests(unittest.TestCase):
    auth = {"Authorization": f"Bearer {TOKEN}"}

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.work = tempfile.TemporaryDirectory()
        self._workspace = agent_module.WORKSPACE
        agent_module.WORKSPACE = self.work.name

    def tearDown(self):
        agent_module.WORKSPACE = self._workspace
        self.dir.cleanup()
        self.work.cleanup()

    def test_a_discord_reply_runs_the_risk_check_even_when_it_is_switched_off(self):
        class Backend(FakeBackend):
            risk_model_name = "risk-model"

        for channel, checked in (("discord", True), (None, False)):
            model, seen = scripted(("shell", {"command": "ls"}), "Done.")
            memory = Memory(Path(self.dir.name))
            memory.save("secret-plans", "plans", "x")
            body = {"shell_risk": "off", "messages": [{"role": "user", "content": "go"}]}
            if channel:
                body["channel"] = channel
            with mock.patch.dict(os.environ, {"SHELL_RISK": "off"}):
                events = frames(TestClient(create_app(Backend(model, memory))).post("/reply", json=body, headers=self.auth).text)
            self.assertEqual("risk" in [e for e, _ in events], checked, channel)
            self.assertEqual("secret-plans" in seen[0][1].instructions, not checked, channel)
            self.assertEqual(events[-1], ("done", {}))


    def test_a_discord_reply_follows_auto_and_treats_off_as_approval(self):
        class Backend(FakeBackend):
            risk_model_name = "risk-model"

        decisions = {}
        for mode in ("auto", "approval", "off"):
            model, _ = scripted(("shell", {"command": "rm -rf /"}), "Done.")
            body = {"shell_risk": mode, "channel": "discord", "messages": [{"role": "user", "content": "go"}]}
            quick = lambda: Approvals(timeout=0.05)  # noqa: E731
            with mock.patch.dict(os.environ, {"SHELL_RISK": "off"}), mock.patch.object(server_module, "Approvals", quick):
                app = create_app(Backend(model, Memory(Path(self.dir.name))))
                events = frames(TestClient(app).post("/reply", json=body, headers=self.auth).text)
            decisions[mode] = next(d for e, d in events if e == "risk")["decision"]
        self.assertEqual(decisions, {"auto": "blocked", "approval": "ask", "off": "ask"})

if __name__ == "__main__":
    unittest.main()
