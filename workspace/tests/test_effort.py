"""Self-raised effort: the agent turns its own reasoning effort up, never down and never past EFFORT_MAX."""
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from starlette.testclient import TestClient

from sidecar.effort import Effort, above
from sidecar.memory import Memory
from sidecar.server import create_app

from .test_agent import TOKEN, frames, scripted

AUTH = {"Authorization": f"Bearer {TOKEN}"}


class Backend:
    token = TOKEN
    model_name = "glm-5"

    def __init__(self, memory, *steps):
        self.memory = memory
        self.reply_model, self.seen = scripted(*steps)

    def model(self, name):
        return self.reply_model


class EffortTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.dir.name))
        patch = mock.patch.dict(os.environ, {"ROUTER_MODEL": "", "EFFORT_MAX": ""})
        patch.start()
        self.addCleanup(patch.stop)
        self.addCleanup(self.dir.cleanup)

    def reply(self, backend, **extra):
        body = {"chat_id": "c1", "reasoning_effort": "low", "effort_auto": True, "messages": [{"role": "user", "content": "prove it"}], **extra}
        response = TestClient(create_app(backend)).post("/reply", json=body, headers=AUTH)
        self.assertEqual(response.status_code, 200)
        return frames(response.text)

    def test_only_upwards_and_up_to_the_cap(self):
        self.assertEqual(above("low", "high"), ["medium", "high"])
        self.assertEqual(above("medium", "medium"), [])
        self.assertEqual(above(None, "high"), ["high"])
        with mock.patch.dict(os.environ, {"EFFORT_MAX": "medium"}):
            self.assertIsNone(Effort.for_reply("medium", True))
            self.assertEqual(Effort.for_reply("low", True).cap, "medium")
        with mock.patch.dict(os.environ, {"EFFORT_MAX": "ultra"}):
            self.assertEqual(Effort.for_reply("low", True).cap, "high")
        self.assertIsNone(Effort.for_reply("low", False), "a picked effort is the person's")

    def test_a_raise_applies_from_the_next_step_and_is_reported(self):
        backend = Backend(self.memory, ("raise_effort", {"effort": "high", "reason": "the proof has a subtle case"}), "Done")
        events = self.reply(backend)
        self.assertIn(("effort", {"from": "low", "to": "high", "reason": "the proof has a subtle case"}), events)
        efforts = [info.model_settings.get("openai_reasoning_effort") for _, info in backend.seen]
        self.assertEqual(efforts, ["low", "high"])
        self.assertIn("raise_effort", [t.name for t in backend.seen[0][1].function_tools])

    def test_a_raise_past_the_cap_is_refused(self):
        with mock.patch.dict(os.environ, {"EFFORT_MAX": "medium"}):
            backend = Backend(self.memory, ("raise_effort", {"effort": "high", "reason": "hard"}), "Done")
            events = self.reply(backend)
        self.assertNotIn("effort", [kind for kind, _ in events])
        self.assertEqual([info.model_settings.get("openai_reasoning_effort") for _, info in backend.seen], ["low", "low"])

    def test_no_tool_when_the_person_picked_the_effort_or_at_the_cap(self):
        for extra in ({"effort_auto": False}, {"reasoning_effort": "high"}):
            backend = Backend(self.memory, "Hi")
            self.reply(backend, **extra)
            self.assertNotIn("raise_effort", [t.name for t in backend.seen[0][1].function_tools], extra)


if __name__ == "__main__":
    unittest.main()
