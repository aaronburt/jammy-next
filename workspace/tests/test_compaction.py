import asyncio
import copy
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from pydantic_ai import ModelRequest, ModelResponse
from pydantic_ai.messages import BinaryContent, TextPart, ToolCallPart, ToolReturnPart, UserPromptPart
from pydantic_ai.models.function import AgentInfo, FunctionModel

from sidecar import compaction
from sidecar.agent import build_agent, stream_reply
from sidecar.compaction import Settings, compact
from sidecar.memory import Memory


def user(text):
    return ModelRequest(parts=[UserPromptPart(content=text)])


def assistant(text):
    return ModelResponse(parts=[TextPart(content=text)])


def chat(count, words=70):
    return [(user if i % 2 == 0 else assistant)(f"Message {i:03d} " + "details " * words) for i in range(count)]


def texts(messages):
    return [p.content for m in messages for p in m.parts if isinstance(p, (UserPromptPart, TextPart))]


class CompactTest(unittest.TestCase):
    """Ported from old Jammy's hermes/tests/test_progressive.py."""

    def test_ages_gradually_and_keeps_a_brief_plus_the_verbatim_tail(self):
        older = chat(100)
        older[0] = user("We decided to keep the original deployment hostname.")
        original = copy.deepcopy(older)

        projected = compact(older, Settings(keep_recent=20), 21_000)

        self.assertEqual(older, original)
        self.assertEqual(projected[1:], older[-19:])
        self.assertEqual(projected[0].parts[1:], older[-20].parts)
        note = projected[0].parts[0].content
        self.assertTrue(note.startswith(compaction.HEADER))
        self.assertIn("We decided to keep the original deployment hostname.", note)
        self.assertLess(len(note), sum(len(t) for t in texts(older[:-20])))
        snippets = {int(line.split("Message ")[1][:3]): len(line) for line in note.splitlines()
                    if line.startswith(("User: Message ", "Assistant: Message "))}
        self.assertGreater(snippets[75], snippets[55])
        self.assertGreater(snippets[55], snippets[30])
        self.assertNotIn(5, snippets)
        self.assertLess(compaction.estimate(projected), 21_000 * compaction.TARGET)

    def test_a_short_chat_or_one_under_the_threshold_is_sent_as_it_is(self):
        self.assertIsNone(compact(chat(10), Settings(keep_recent=20), 1_000))
        self.assertIsNone(compact(chat(100), Settings(keep_recent=20), 1_000_000))

    def test_disabled_means_no_change(self):
        self.assertIsNone(compact(chat(100), Settings(enabled=False), 21_000))

    def test_overhead_counts_towards_the_threshold(self):
        messages = chat(40)
        window = int(compaction.estimate(messages) / compaction.THRESHOLD) + 100
        self.assertIsNone(compact(messages, Settings(), window))
        self.assertIsNotNone(compact(messages, Settings(), window, overhead=200))

    def test_never_splits_recent_tool_calls_from_results(self):
        history = [user("large prior log " * 2_000)]
        for n in range(3):
            history += [
                user("Recent genuine message"),
                ModelResponse(parts=[TextPart(content="Checking."), ToolCallPart("shell", {"command": "ls"}, tool_call_id=f"c{n}")]),
                ModelRequest(parts=[ToolReturnPart("shell", "retained result", tool_call_id=f"c{n}")]),
                assistant("Response from current work"),
            ]
        projected = compact(history, Settings(keep_recent=4), 8_000)
        self.assertEqual(projected[1:], history[-7:])
        self.assertEqual(projected[0].parts[-1], history[-8].parts[0])
        self.assertNotIn(history[0], projected)
        calls = {p.tool_call_id for m in projected for p in m.parts if isinstance(p, ToolCallPart)}
        returns = {p.tool_call_id for m in projected for p in m.parts if isinstance(p, ToolReturnPart)}
        self.assertEqual(calls, returns)

    def test_the_cut_moves_back_to_a_user_prompt(self):
        history = [*chat(60)]
        history += [
            user("Run the build"),
            ModelResponse(parts=[ToolCallPart("shell", {"command": "make"}, tool_call_id="a")]),
            ModelRequest(parts=[ToolReturnPart("shell", "ok", tool_call_id="a")]),
            ModelResponse(parts=[ToolCallPart("shell", {"command": "make test"}, tool_call_id="b")]),
            ModelRequest(parts=[ToolReturnPart("shell", "ok", tool_call_id="b")]),
            assistant("Built and tested."),
            user("Thanks, now deploy"),
            assistant("Deployed."),
        ]
        projected = compact(history, Settings(keep_recent=4), 9_000)
        self.assertEqual(projected[0].parts[-1].content, "Run the build")
        self.assertEqual(projected[1:], history[-7:])

    def test_pins_are_kept_verbatim_only_when_their_message_was_dropped(self):
        pinned = "Use the exact identifier jammy-123.\nKeep the punctuation."
        older = chat(100)
        older[1] = assistant(pinned)
        recent = "Message 099 " + "details " * 70
        projected = compact(older, Settings(keep_recent=20, pins=(("assistant", pinned), ("user", recent))), 21_000)
        note = projected[0].parts[0].content
        self.assertIn("Pinned messages, quoted verbatim:\nAssistant:\n" + pinned, note)
        self.assertNotIn("User:\n" + recent, note)

    def test_images_are_counted_and_kept_in_the_tail(self):
        image = BinaryContent(data=b"\x89PNG", media_type="image/png")
        latest = ModelRequest(parts=[UserPromptPart(content=["The new screenshot", image])])
        self.assertGreaterEqual(compaction.estimate([latest]), compaction.IMAGE_TOKENS)
        projected = compact([*chat(100), latest], Settings(keep_recent=4), 21_000)
        self.assertEqual(projected[-1], latest)

    def test_settings_are_checked(self):
        self.assertEqual(Settings.parse(None), Settings())
        self.assertEqual(Settings.parse({"enabled": False}).enabled, False)
        self.assertEqual(Settings.parse({"keep_recent": 8, "pins": [{"role": "user", "text": "x"}]}).pins, (("user", "x"),))
        for bad in ("yes", {"enabled": 1}, {"keep_recent": 3}, {"keep_recent": 61}, {"keep_recent": True},
                    {"pins": [{"role": "tool", "text": "x"}]}, {"pins": [{"role": "user", "text": "x" * 4_001}]},
                    {"pins": [{"role": "user", "text": "x"}] * 6}):
            with self.assertRaises(ValueError, msg=bad):
                Settings.parse(bad)

    def test_the_context_window_comes_from_the_environment_or_defaults_to_128k(self):
        with mock.patch.dict(os.environ, {"CONTEXT_WINDOW": "200000"}):
            self.assertEqual(compaction.context_window(), 200_000)
        with mock.patch.dict(os.environ, {"CONTEXT_WINDOW": ""}):
            self.assertEqual(compaction.context_window(), 128_000)
            self.assertEqual(compaction.context_window(mock.Mock(context_window=32_000)), 32_000)


class ReplyTest(unittest.TestCase):
    def run_reply(self, messages, settings, window):
        seen = []

        async def answer(sent, info: AgentInfo):
            seen.append(sent)
            yield "ok"

        agent = build_agent(FunctionModel(stream_function=answer), tools=False)

        async def go():
            with mock.patch.dict(os.environ, {"CONTEXT_WINDOW": str(window)}), \
                    mock.patch("sys.stderr") as stderr:
                frames = [f async for f in stream_reply(agent, Memory(self.tmp), messages, compaction=settings)]
            return frames, stderr

        frames, stderr = asyncio.run(go())
        self.assertIn("event: done", frames[-1])
        return seen[0], "".join(str(c.args[0]) for c in stderr.write.call_args_list)

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())

    def long_chat(self):
        out = [{"role": "user" if i % 2 == 0 else "assistant", "content": f"Message {i:03d} " + "details " * 70}
               for i in range(100)]
        return out + [{"role": "user", "content": "And now?"}]

    def test_a_long_chat_sends_a_shorter_request(self):
        sent, log = self.run_reply(self.long_chat(), Settings(keep_recent=10), 20_000)
        self.assertEqual(len(sent), 11)
        self.assertTrue(sent[0].parts[0].content.startswith(compaction.HEADER))
        self.assertEqual(sent[-1].parts[-1].content, "And now?")
        self.assertIn("auto-compact sent 11 of 101 messages", log)

    def test_disabled_sends_the_whole_chat(self):
        sent, log = self.run_reply(self.long_chat(), Settings(enabled=False), 20_000)
        self.assertEqual(len(sent), 101)
        self.assertEqual(log, "")


if __name__ == "__main__":
    unittest.main()
