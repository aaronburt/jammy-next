import json
import tempfile
import unittest
from pathlib import Path

from pydantic_ai import ModelHTTPError
from pydantic_ai.messages import ModelRequest, ModelResponse, TextPart, ToolReturnPart
from pydantic_ai.models.function import AgentInfo, DeltaThinkingPart, DeltaToolCall, FunctionModel
from starlette.testclient import TestClient

from sidecar import agent as agent_module
from sidecar.agent import BadRequest, build_agent, parse_request, stream_reply
from sidecar.memory import Memory
from sidecar.server import create_app

TOKEN = "secret-token"


def scripted(*steps):
    """A model that answers each request with the next step: a string, or (tool name, args)."""
    queue = list(steps)
    seen = []

    async def stream(messages, info: AgentInfo):
        seen.append((messages, info))
        step = queue.pop(0)
        if callable(step):
            step = step()
        if isinstance(step, str):
            for word in step.split(" "):
                yield word + " "
        else:
            name, args = step
            yield {0: DeltaThinkingPart(content="I should ")}
            yield {0: DeltaThinkingPart(content="use a tool.")}
            yield {1: DeltaToolCall(name=name, json_args=json.dumps(args))}

    async def whole(messages, info: AgentInfo):
        seen.append((messages, info))
        step = queue.pop(0)
        return ModelResponse(parts=[TextPart(content=step)])

    return FunctionModel(whole, stream_function=stream), seen


def frames(raw):
    out = []
    for block in raw.split("\n\n"):
        if not block.strip() or block.startswith(":"):
            continue
        event, data = block.split("\n")
        assert event.startswith("event: ") and data.startswith("data: ")
        out.append((event[7:], json.loads(data[6:])))
    return out


async def collect(agent, memory, messages):
    return frames("".join([f async for f in stream_reply(agent, memory, messages)]))


class RequestTests(unittest.TestCase):
    def test_system_history_and_the_last_user_turn_are_separated(self):
        system, history, prompt = parse_request([
            {"role": "system", "content": "Be Jammy."},
            {"role": "user", "content": "one"},
            {"role": "assistant", "content": "two"},
            {"role": "user", "content": [{"type": "text", "text": "three"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}]},
        ])
        self.assertEqual(system, "Be Jammy.")
        self.assertEqual(len(history), 2)
        self.assertEqual(prompt[0], "three")
        self.assertEqual(prompt[1].media_type, "image/png")

    def test_a_request_must_end_with_the_user(self):
        for bad in [None, [], [{"role": "assistant", "content": "hi"}]]:
            with self.assertRaises(BadRequest):
                parse_request(bad)


class ReplyTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.dir.name))
        self.work = tempfile.TemporaryDirectory()
        self._workspace = agent_module.WORKSPACE
        agent_module.WORKSPACE = self.work.name

    def tearDown(self):
        agent_module.WORKSPACE = self._workspace
        self.dir.cleanup()
        self.work.cleanup()

    async def test_a_shell_command_is_run_and_its_output_reaches_the_model(self):
        model, seen = scripted(("shell", {"command": "echo from-the-shell"}), "It printed it.")
        out = await collect(build_agent(model), self.memory, [{"role": "user", "content": "run it"}])
        self.assertEqual([e for e, _ in out], ["reasoning", "reasoning", "tool.start", "tool.end", "text", "text", "text", "done"])
        self.assertEqual("".join(d["delta"] for e, d in out if e == "reasoning"), "I should use a tool.")
        tool, result = out[2][1], out[3][1]
        self.assertEqual((tool["tool"], tool["label"], tool["emoji"], tool["args"]), (
            "shell", "echo from-the-shell", "💻", {"command": "echo from-the-shell"},
        ))
        self.assertEqual(result, {
            "id": tool["id"], "ok": True, "output": "from-the-shell\n\n[exit status 0]", "truncated": False,
        })
        text = "".join(d["delta"] for e, d in out if e == "text")
        self.assertEqual(text.strip(), "It printed it.")
        self.assertEqual(out[-1], ("done", {}))
        returned = [p for m in seen[1][0] if isinstance(m, ModelRequest) for p in m.parts if isinstance(p, ToolReturnPart)]
        self.assertIn("from-the-shell", returned[0].content)

    async def test_tool_event_caps_output_without_cutting_a_character(self):
        content = "x" + "🍓" * 5_000
        self.memory.save("large", "A large memory", content)
        model, seen = scripted(("recall", {"name": "large"}), "Done.")
        out = await collect(build_agent(model), self.memory, [{"role": "user", "content": "recall large"}])
        result = next(data for event, data in out if event == "tool.end")
        self.assertTrue(result["truncated"])
        self.assertEqual(result["output"], "x" + "🍓" * 4_095)
        returned = [p for m in seen[1][0] if isinstance(m, ModelRequest) for p in m.parts if isinstance(p, ToolReturnPart)]
        self.assertEqual(returned[0].content, content + "\n")

    async def test_the_memory_index_and_workspace_notes_are_in_the_instructions_every_turn(self):
        self.memory.save("user-name", "The user's name", "Aaron")
        model, seen = scripted("ok")
        await collect(build_agent(model), self.memory, [{"role": "system", "content": "Be Jammy."}, {"role": "user", "content": "hi"}])
        instructions = seen[0][1].instructions
        self.assertIn("Be Jammy.", instructions)
        self.assertIn("- user-name: The user's name", instructions)
        self.assertIn("passwordless sudo", instructions)

    async def test_remember_and_recall_use_the_memory_folder(self):
        model, _ = scripted(
            ("remember", {"name": "likes", "description": "What the user likes", "content": "Tea."}),
            ("recall", {"name": "likes"}),
            "Done.",
        )
        out = await collect(build_agent(model), self.memory, [{"role": "user", "content": "remember tea"}])
        self.assertEqual([d["tool"] for e, d in out if e == "tool.start"], ["remember", "recall"])
        self.assertIn("- likes: What the user likes", self.memory.index())

    async def test_a_bad_memory_name_goes_back_to_the_model_instead_of_ending_the_reply(self):
        model, _ = scripted(("remember", {"name": "../x", "description": "d", "content": "c"}), "Sorry.")
        out = await collect(build_agent(model), self.memory, [{"role": "user", "content": "hi"}])
        self.assertEqual(out[-1], ("done", {}))
        self.assertFalse(any(e == "error" for e, _ in out))

    async def test_a_provider_error_is_shown_as_it_came(self):
        def fail():
            raise ModelHTTPError(429, "glm-5", {"error": {"message": "Rate limit reached"}})

        model, _ = scripted(fail)
        out = await collect(build_agent(model), self.memory, [{"role": "user", "content": "hi"}])
        self.assertEqual(len(out), 1)
        self.assertEqual(out[0][0], "error")
        message = out[0][1]["message"]
        self.assertIn("429", message)
        self.assertIn("Rate limit reached", message)


class FakeBackend:
    token = TOKEN

    def __init__(self, model, memory):
        self._model, self.memory = model, memory

    def model(self, name):
        return self._model


class ServerTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        model, self.seen = scripted("Hello there")
        self.client = TestClient(create_app(FakeBackend(model, Memory(Path(self.dir.name)))))
        self.auth = {"Authorization": f"Bearer {TOKEN}"}

    def tearDown(self):
        self.dir.cleanup()

    def test_nothing_works_without_the_token(self):
        body = {"messages": [{"role": "user", "content": "hi"}]}
        self.assertEqual(self.client.post("/reply", json=body).status_code, 401)
        self.assertEqual(self.client.post("/reply", json=body, headers={"Authorization": "Bearer nope"}).status_code, 401)
        self.assertEqual(self.client.post("/complete", json=body).status_code, 401)
        self.assertEqual(self.client.get("/healthz").status_code, 200)

    def test_a_bad_request_is_a_400(self):
        for body in [{}, {"messages": []}, {"messages": [{"role": "assistant", "content": "x"}]}]:
            self.assertEqual(self.client.post("/reply", json=body, headers=self.auth).status_code, 400)

    def test_reply_streams_server_sent_events(self):
        response = self.client.post("/reply", json={"messages": [{"role": "user", "content": "hi"}]}, headers=self.auth)
        self.assertEqual(response.status_code, 200)
        self.assertTrue(response.headers["content-type"].startswith("text/event-stream"))
        self.assertEqual(frames(response.text), [("text", {"delta": "Hello "}), ("text", {"delta": "there "}), ("done", {})])

    def test_reply_reuses_the_session_only_within_the_same_chat(self):
        model, seen = scripted("First", "Second", "Third")
        client = TestClient(create_app(FakeBackend(model, Memory(Path(self.dir.name)))))
        for chat_id in ("alpha", "alpha", "beta"):
            body = {"chat_id": chat_id, "messages": [{"role": "user", "content": "hi"}]}
            self.assertEqual(client.post("/reply", json=body, headers=self.auth).status_code, 200)
        sessions = [info.model_settings["extra_headers"]["x-litellm-session-id"] for _, info in seen]
        self.assertTrue(all(session.startswith("ses_") for session in sessions))
        self.assertEqual(sessions[0], sessions[1])
        self.assertNotEqual(sessions[0], sessions[2])

    def test_complete_returns_the_text_and_cannot_use_tools(self):
        response = self.client.post("/complete", json={"messages": [{"role": "user", "content": "hi"}]}, headers=self.auth)
        self.assertEqual(response.status_code, 200)
        self.assertEqual(response.json()["text"].strip(), "Hello there")
        self.assertEqual(self.seen[0][1].function_tools, [])
        self.assertTrue(self.seen[0][1].model_settings["extra_headers"]["x-litellm-session-id"].startswith("ses_"))


if __name__ == "__main__":
    unittest.main()
