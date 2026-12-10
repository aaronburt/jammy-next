import json
import os
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

from pydantic_ai.exceptions import ModelRetry, ToolFailed
from starlette.testclient import TestClient

from sidecar.agent import build_agent, stream_reply
from sidecar.jobs import Scheduler, describe
from sidecar.memory import Memory
from sidecar.server import create_app
from tests.test_agent import TOKEN, FakeBackend, frames, scripted

JOB = {
    "id": "a" * 32, "name": "Backups", "schedule": "0 9 * * 1-5", "timezone": "Europe/London", "once": False,
    "enabled": True, "next_run": 1797238800, "last_status": None,
}


class FakeJammy:
    """The Jammy server's /internal/jobs routes, answering from `replies` and recording what it was sent."""

    def __init__(self):
        self.seen, self.replies = [], []
        fake = self

        class Handler(BaseHTTPRequestHandler):
            def handle_request(self):
                length = int(self.headers.get("Content-Length") or 0)
                body = json.loads(self.rfile.read(length)) if length else None
                fake.seen.append((self.command, self.path, self.headers.get("Authorization"), body))
                status, payload = fake.replies.pop(0)
                data = json.dumps(payload).encode() if payload is not None else b""
                self.send_response(status)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            do_GET = do_POST = do_DELETE = handle_request

            def log_message(self, *args):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


class SchedulerTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.jammy = FakeJammy()
        self.scheduler = Scheduler(self.jammy.url, "s3cret")
        self.memory_dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.memory_dir.name))

    def tearDown(self):
        self.jammy.close()
        self.memory_dir.cleanup()

    async def run_tools(self, *steps):
        model, seen = scripted(*steps, "Done.")
        agent = build_agent(model, scheduler=self.scheduler)
        out = frames("".join([f async for f in stream_reply(agent, self.memory, [{"role": "user", "content": "go"}], scheduling=True)]))
        return out, seen

    async def test_the_agent_schedules_lists_and_cancels_through_the_servers_internal_routes(self):
        self.jammy.replies = [(201, JOB), (200, {"timezone": "Europe/London", "jobs": [JOB]}), (204, None)]
        args = {"name": "Backups", "schedule": "0 9 * * 1-5", "prompt": "Check the backups.", "timezone": "Europe/London"}
        out, _ = await self.run_tools(
            ("schedule_job", args), ("list_jobs", {}), ("cancel_job", {"job_id": JOB["id"]}),
        )
        self.assertEqual(
            [(method, path, auth) for method, path, auth, _ in self.jammy.seen],
            [("POST", "/internal/jobs", "Bearer s3cret"), ("GET", "/internal/jobs", "Bearer s3cret"),
             ("DELETE", "/internal/jobs/" + JOB["id"], "Bearer s3cret")],
        )
        self.assertEqual(self.jammy.seen[0][3], {**args, "once": False, "level": "quick"})
        results = [data["output"] for event, data in out if event == "tool.end"]
        self.assertIn("Scheduled. Backups", results[0])
        self.assertIn("next run Mon 2026-12-14 09:00 GMT", results[0])
        self.assertIn("[id " + JOB["id"] + "]", results[1])
        self.assertEqual(results[2], "Job cancelled.")
        self.assertEqual([data["emoji"] for event, data in out if event == "tool.start"], ["⏰"] * 3)

    async def test_the_scheduling_note_is_in_the_prompt_only_when_the_tools_are_there(self):
        self.jammy.replies = []
        model, seen = scripted("Hi")
        await stream_reply_all(build_agent(model, scheduler=self.scheduler), self.memory, scheduling=True)
        self.assertIn("schedule_job", seen[0][1].instructions)
        self.assertIn("Saved tasks", seen[0][1].instructions)
        self.assertIn("Right now it is", seen[0][1].instructions)
        model, seen = scripted("Hi")
        await stream_reply_all(build_agent(model), self.memory)
        self.assertNotIn("schedule_job", seen[0][1].instructions)
        self.assertNotIn("Saved tasks", seen[0][1].instructions)
        self.assertNotIn("schedule_job", {tool.name for tool in seen[0][1].function_tools})

    async def test_a_refused_job_comes_back_to_the_model_with_the_reason_and_a_dead_server_fails_the_tool(self):
        self.jammy.replies = [(400, {"error": "The schedule needs five fields."}), (404, {"error": "No such job."}), (503, {"error": "Scheduled jobs are off."})]
        with self.assertRaisesRegex(ModelRetry, "five fields"):
            await self.scheduler.call("POST", body={})
        with self.assertRaisesRegex(ModelRetry, "list_jobs"):
            await self.scheduler.call("DELETE", "/" + "b" * 32)
        with self.assertRaisesRegex(ToolFailed, "Scheduled jobs are off"):
            await self.scheduler.call("GET")
        self.jammy.close()
        with self.assertRaises(ToolFailed):
            await self.scheduler.call("GET")

    def test_describe_says_when_a_job_runs_next_or_that_it_is_paused(self):
        self.assertIn("`0 9 * * 1-5` Europe/London, next run Mon 2026-12-14 09:00 GMT", describe(JOB))
        self.assertIn("paused", describe({**JOB, "enabled": False, "next_run": None, "last_status": "ok"}))
        self.assertIn("(once)", describe({**JOB, "once": True}))

    def test_the_scheduler_needs_the_servers_address_and_the_token(self):
        with mock.patch.dict(os.environ, {}, clear=True):
            self.assertIsNone(Scheduler.from_env())
        with mock.patch.dict(os.environ, {"JAMMY_URL": "http://jammy:8080", "WORKSPACE_TOKEN": "t"}, clear=True):
            self.assertEqual(Scheduler.from_env().url, "http://jammy:8080/internal/jobs")


async def stream_reply_all(agent, memory, **kwargs):
    return [f async for f in stream_reply(agent, memory, [{"role": "user", "content": "hi"}], **kwargs)]


class JobRunTests(unittest.TestCase):
    """A scheduled run is a normal reply that can't schedule more jobs."""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()

    def tearDown(self):
        self.dir.cleanup()

    def tools_for(self, body):
        model, seen = scripted("Hi")
        client = TestClient(create_app(FakeBackend(model, Memory(Path(self.dir.name)))))
        env = {"JAMMY_URL": "http://jammy:8080", "WORKSPACE_TOKEN": TOKEN}
        with mock.patch.dict(os.environ, env):
            response = client.post("/reply", json=body, headers={"Authorization": f"Bearer {TOKEN}"})
        self.assertEqual(response.status_code, 200)
        return {tool.name for tool in seen[0][1].function_tools}, seen[0][1].instructions

    def test_a_chat_reply_has_the_job_tools_and_a_job_run_does_not(self):
        messages = [{"role": "user", "content": "hi"}]
        tools, instructions = self.tools_for({"messages": messages})
        self.assertTrue({"schedule_job", "list_jobs", "cancel_job"} <= tools)
        self.assertIn("schedule_job", instructions)
        tools, instructions = self.tools_for({"messages": messages, "job": True})
        self.assertFalse({"schedule_job", "list_jobs", "cancel_job"} & tools)
        self.assertNotIn("schedule_job", instructions)
        self.assertIn("shell", tools)
