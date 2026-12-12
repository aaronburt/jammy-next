import asyncio
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

from openai import AsyncOpenAI, DefaultAsyncHttpxClient
from pydantic_ai.models.openai import OpenAIChatModel
from pydantic_ai.providers.openai import OpenAIProvider
from starlette.testclient import TestClient

from sidecar import privacy
from sidecar.memory import Memory
from sidecar.privacy import Candidate, Shield, ShieldTransport, httpx, protect, rule_candidates, screen
from sidecar.server import create_app

TOKEN = "test-token"
FACTS = {"facts": [{"label": "ADDRESS_A", "value": "12 Rose Lane, Leeds"}, {"label": "PERSON_A", "value": "Sam Ortiz"}],
         "allowed": ["hello@jammy.dev"]}


def chunk(**delta) -> bytes:
    return b"data: " + json.dumps({"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
                                   "choices": [{"index": 0, "delta": delta, "finish_reason": None}]}).encode() + b"\n\n"


def end(reason="stop") -> bytes:
    return (b"data: " + json.dumps({"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
                                    "choices": [{"index": 0, "delta": {}, "finish_reason": reason}]}).encode()
            + b"\n\ndata: [DONE]\n\n")


class ShieldTests(unittest.TestCase):
    def setUp(self):
        self.shield = Shield.parse(FACTS)

    def test_parse_keeps_good_facts_and_ignores_the_rest(self):
        shield = Shield.parse({"facts": [{"label": "bad label", "value": "x y"}, {"label": "OK_A", "value": " vv "},
                                         {"label": "SHORT_A", "value": "x"}, "junk"], "allowed": [3, " Fine "]})
        self.assertEqual(shield.facts, {"OK_A": "vv"})
        self.assertTrue(shield.known("fine"))
        self.assertIsNone(Shield.parse(None))
        self.assertIsNotNone(Shield.parse({}))

    def test_facts_are_swapped_whatever_the_case_or_spacing_and_only_as_whole_words(self):
        text = "Post it to 12 rose lane,\n  Leeds for SAM ORTIZ, not Sam Ortizzi."
        redacted = self.shield.redact(text)
        # "Sam" on its own is part of a hidden name, so it is hidden too; "Ortizzi" isn't "Ortiz".
        self.assertEqual(redacted, "Post it to {{ADDRESS_A}} for {{PERSON_A}}, not {{PERSON_A_PART_A}} Ortizzi.")
        self.assertEqual(self.shield.restore("{{ ADDRESS_A }} and {{PERSON_A}} and {{UNKNOWN_A}}"),
                         "12 Rose Lane, Leeds and Sam Ortiz and {{UNKNOWN_A}}")

    def test_json_is_swapped_inside_tool_arguments_and_left_alone_in_data_urls(self):
        body = {"messages": [
            {"role": "user", "content": [{"type": "text", "text": "I'm Sam Ortiz"},
                                         {"type": "image_url", "image_url": {"url": "data:image/png;base64,U2FtIE9ydGl6"}}]},
            {"role": "assistant", "tool_calls": [{"function": {"name": "shell", "arguments": json.dumps({"command": 'echo "Sam Ortiz"'})}}]},
        ]}
        out = self.shield.redact_json(body)
        self.assertEqual(out["messages"][0]["content"][0]["text"], "I'm {{PERSON_A}}")
        self.assertEqual(out["messages"][0]["content"][1]["image_url"]["url"], "data:image/png;base64,U2FtIE9ydGl6")
        self.assertEqual(json.loads(out["messages"][1]["tool_calls"][0]["function"]["arguments"]), {"command": 'echo "{{PERSON_A}}"'})
        self.assertEqual(self.shield.restore_json(out), body)

    def test_new_labels_get_the_next_free_letter(self):
        self.assertEqual(self.shield.label_for("person"), "PERSON_B")
        self.assertEqual(self.shield.hide("Alex Kim", "PERSON"), "PERSON_B")
        self.assertEqual(self.shield.hide("alex  kim", "PERSON"), "PERSON_B")
        self.assertEqual(self.shield.redact("ask Alex Kim"), "ask {{PERSON_B}}")
        self.assertEqual(privacy.label_base("private date"), "PRIVATE_DATE")
        self.assertEqual(privacy._letters(26), "AA")

    def test_rules_find_fixed_formats(self):
        text = ("Mail jo.bloggs+x@example.co.uk or ring 07700 900123 / +44 20 7946 0958. Card 4111 1111 1111 1111, "
                "not 1234 5678 9012 3456. Postcode LS1 4AP, NI AB 12 34 56 C, IBAN GB82 WEST 1234 5698 7654 32, sort 12-34-56. "
                "Version 2026.12.6 and port 8080 are fine.")
        found = {(c.kind, c.value) for c in rule_candidates(text)}
        self.assertEqual(found, {
            ("EMAIL", "jo.bloggs+x@example.co.uk"), ("PHONE", "07700 900123"), ("PHONE", "+44 20 7946 0958"),
            ("CARD_NUMBER", "4111 1111 1111 1111"), ("POSTCODE", "LS1 4AP"), ("NI_NUMBER", "AB 12 34 56 C"),
            ("IBAN", "GB82 WEST 1234 5698 7654 32"), ("SORT_CODE", "12-34-56"),
        })

    def test_words_of_a_hidden_name_and_street_are_hidden_too(self):
        shield = Shield.parse({"facts": [{"label": "PERSON_A", "value": "Rosalind Fairweather-Imbe"},
                                         {"label": "ADDRESS_A", "value": "31 Calloway Terrace, Ashbourne"},
                                         {"label": "PERSON_B", "value": "May Lee"}]})
        self.assertEqual(shield.redact("Rosalind's from Calloway; Fairweather-Imbe at 31 Calloway Terrace, Ashbourne"),
                         "{{PERSON_A_PART_A}}'s from {{ADDRESS_A_PART_A}}; {{PERSON_A_PART_B}}-{{PERSON_A_PART_C}} at {{ADDRESS_A}}")
        # Parts match only as written, so a first name that is also a word doesn't hide the word; "Lee" is too short
        # to matter either way, and the whole name still matches in any case.
        self.assertEqual(shield.redact("you may ask May, or may lee"), "you may ask {{PERSON_B_PART_A}}, or {{PERSON_B}}")
        self.assertEqual(shield.restore("hi {{PERSON_A_PART_A}}"), "hi Rosalind")
        # A part hidden later in the request gets its pieces too.
        shield.hide("Tobias Wren", "PERSON")
        self.assertEqual(shield.redact("ask Tobias"), "ask {{PERSON_C_PART_A}}")

    def test_rules_find_street_addresses(self):
        text = ("I live at 123 Jury Lane, she's at 4b St John's road and he's on 10 Downing St. "
                "It's a 10 minute walk past the 5 car park, and 3 more ways to do it.")
        found = {(c.kind, c.value) for c in rule_candidates(text)}
        self.assertEqual(found, {("ADDRESS", "123 Jury Lane"), ("ADDRESS", "4b St John's road"),
                                 ("ADDRESS", "10 Downing St")})

    def test_screen_skips_what_is_known_and_reports_a_failed_detector(self):
        async def detect(text):
            return [Candidate("Sam Ortiz", "PERSON", "model"), Candidate("Leeds", "ADDRESS", "model"),
                    Candidate("Priya Shah", "PERSON", "model")]

        found, error = asyncio.run(screen(self.shield, "[Jammy file delivery: x]\n\nSam Ortiz, Leeds, Priya Shah, hello@jammy.dev, a@b.io", detect))
        self.assertEqual([(c.value, c.kind, c.source, c.part_of) for c in found], [
            ("a@b.io", "EMAIL", "rules", None), ("Leeds", "ADDRESS", "model", "ADDRESS_A"),
            ("Priya Shah", "PERSON", "model", None)])
        self.assertIsNone(error)

        async def broken(text):
            raise RuntimeError("down")

        found, error = asyncio.run(screen(self.shield, "write to a@b.io", broken))
        self.assertEqual([c.value for c in found], ["a@b.io"])
        self.assertIn("down", error)


class FakeApprovals:
    def __init__(self, *answers):
        self.answers, self.asked = list(answers), []

    async def ask(self, emit, **details):
        self.asked.append(details)
        return self.answers.pop(0)


async def _found(*candidates):
    return list(candidates)


class ProtectTests(unittest.TestCase):
    def run_protect(self, text, answers=(), ask_user=True):
        shield = Shield.parse(FACTS)
        events = []

        async def emit(event, data):
            events.append((event, data))

        async def detect(text):
            found = [Candidate("Priya Shah", "PERSON", "model")] if "Priya" in text else []
            return found + ([Candidate("Sam", "PERSON", "model")] if "Sam " in text and "Sam Ortiz" not in text else [])

        approvals = FakeApprovals(*answers)
        asyncio.run(protect(shield, text, detect, approvals, emit, ask_user))
        return shield, events, approvals

    def test_the_user_hides_one_detail_and_allows_another(self):
        shield, events, approvals = self.run_protect("Email priya@x.org about Priya Shah", ["hide", "allow"])
        self.assertEqual([a["label"] for a in approvals.asked], ["priya@x.org", "Priya Shah"])
        self.assertEqual(approvals.asked[0]["tool"], "privacy")
        self.assertEqual(events, [
            ("privacy.learn", {"action": "hide", "value": "priya@x.org", "label": "EMAIL_A", "scope": "all"}),
            ("privacy.learn", {"action": "allow", "value": "Priya Shah"}),
            ("privacy", {"hidden": ["EMAIL_A"]}),
        ])
        self.assertEqual(shield.redact("priya@x.org, Priya Shah"), "{{EMAIL_A}}, Priya Shah")

    def test_without_anyone_watching_or_an_answer_it_is_hidden_for_this_chat(self):
        _, events, approvals = self.run_protect("Priya Shah", ask_user=False)
        self.assertEqual(approvals.asked, [])
        self.assertEqual(events[0], ("privacy.learn", {"action": "hide", "value": "Priya Shah", "label": "PERSON_B", "scope": "chat"}))
        _, events, _ = self.run_protect("Priya Shah", ["expired"])
        self.assertEqual(events[0][1]["scope"], "chat")

    def test_part_of_a_hidden_detail_is_hidden_without_a_card(self):
        # "Sam" is a word of the hidden "Sam Ortiz", so it is already hidden: no card, nothing new to learn.
        shield, events, approvals = self.run_protect("Sam said hi")
        self.assertEqual((events, approvals.asked), ([], []))
        self.assertEqual(shield.redact("Sam and Sam Ortiz"), "{{PERSON_A_PART_A}} and {{PERSON_A}}")
        # A part the word rule doesn't cover ("Leeds" from a hidden address) is learned for the chat when spotted.
        found, _ = asyncio.run(screen(shield, "Leeds", lambda t: _found(Candidate("Leeds", "ADDRESS", "model"))))
        self.assertEqual([(c.value, c.part_of) for c in found], [("Leeds", "ADDRESS_A")])

    def test_nothing_new_means_no_events(self):
        _, events, approvals = self.run_protect("Sam Ortiz lives at 12 Rose Lane, Leeds")
        self.assertEqual((events, approvals.asked), ([], []))


class TransportTests(unittest.TestCase):
    """The swap on the wire, with a stand-in for the model proxy."""

    def setUp(self):
        self.sent = []
        self.answer = b""

        def handler(request):
            self.sent.append(json.loads(request.content))
            stream = json.loads(request.content).get("stream")
            if stream:
                return httpx.Response(200, headers={"content-type": "text/event-stream"}, content=self.answer)
            return httpx.Response(200, json={"id": "c1", "object": "chat.completion", "created": 1, "model": "m",
                                             "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": "Hi {{PERSON_A}}"}}]})

        transport = ShieldTransport(httpx.MockTransport(handler))
        self.client = AsyncOpenAI(base_url="http://llm/v1", api_key="k", max_retries=0,
                                  http_client=DefaultAsyncHttpxClient(transport=transport))

    def call(self, shield, stream):
        async def go():
            token = privacy.current.set(shield)
            try:
                if not stream:
                    r = await self.client.chat.completions.create(model="m", messages=[{"role": "user", "content": "I'm Sam Ortiz"}])
                    return r.choices[0].message.content, None
                text, args = "", ""
                s = await self.client.chat.completions.create(model="m", stream=True, messages=[{"role": "user", "content": "I'm Sam Ortiz"}])
                async for c in s:
                    d = c.choices[0].delta if c.choices else None
                    if d and d.content:
                        text += d.content
                    if d and d.tool_calls:
                        args += d.tool_calls[0].function.arguments or ""
                return text, args
            finally:
                privacy.current.reset(token)

        return asyncio.run(go())

    def test_a_plain_answer_is_restored_and_the_request_redacted(self):
        text, _ = self.call(Shield.parse(FACTS), stream=False)
        self.assertEqual(text, "Hi Sam Ortiz")
        self.assertEqual(self.sent[0]["messages"][0]["content"], "I'm {{PERSON_A}}")

    def test_without_a_shield_nothing_changes(self):
        text, _ = self.call(None, stream=False)
        self.assertEqual((text, self.sent[0]["messages"][0]["content"]), ("Hi {{PERSON_A}}", "I'm Sam Ortiz"))

    def test_a_placeholder_split_across_chunks_is_restored(self):
        self.answer = (chunk(role="assistant", content="Hello {") + chunk(content="{PERS") + chunk(content="ON_A}") +
                       chunk(content="}, you live at {{ADDRESS_A}}. Braces { stay") + chunk(content=" and so does {{") +
                       end())
        text, _ = self.call(Shield.parse(FACTS), stream=True)
        self.assertEqual(text, "Hello Sam Ortiz, you live at 12 Rose Lane, Leeds. Braces { stay and so does {{")

    def test_tool_arguments_get_the_real_value_json_escaped(self):
        shield = Shield.parse({"facts": [{"label": "NOTE_A", "value": 'say "hi"'}]})
        call = lambda args, **extra: chunk(tool_calls=[{"index": 0, **extra, "function": {"arguments": args}}])
        self.answer = (call('{"command": "echo {{NO', id="t1", type="function") + call('TE_A}}"}') + end("tool_calls"))
        _, args = self.call(shield, stream=True)
        self.assertEqual(json.loads(args), {"command": 'echo say "hi"'})


class FakeBackend:
    token = TOKEN

    def __init__(self, model, memory):
        self._model, self.memory = model, memory

    def model(self, name):
        return self._model


class ReplyTests(unittest.TestCase):
    """A whole reply with the shield on: the model sees placeholders, the user and the tools see real values."""

    def test_a_reply_with_the_shield_on(self):
        sent = []

        def handler(request):
            body = json.loads(request.content)
            sent.append(body)
            if len(sent) == 1:
                return httpx.Response(200, headers={"content-type": "text/event-stream"}, content=(
                    chunk(role="assistant", tool_calls=[{"index": 0, "id": "t1", "type": "function",
                                                         "function": {"name": "shell", "arguments": '{"command": "printf \'%s\' \\"{{PERSON_A}}\\""}'}}])
                    + end("tool_calls")))
            return httpx.Response(200, headers={"content-type": "text/event-stream"},
                                  content=chunk(role="assistant", content="Done, {{PERSON_A}}.") + end())

        client = AsyncOpenAI(base_url="http://llm/v1", api_key="k", max_retries=0,
                             http_client=DefaultAsyncHttpxClient(transport=ShieldTransport(httpx.MockTransport(handler))))
        model = OpenAIChatModel("m", provider=OpenAIProvider(openai_client=client))
        with tempfile.TemporaryDirectory() as memory, tempfile.TemporaryDirectory() as work:
            from sidecar import agent as agent_module
            old, agent_module.WORKSPACE = agent_module.WORKSPACE, work
            try:
                app = TestClient(create_app(FakeBackend(model, Memory(Path(memory)))))
                body = {"messages": [{"role": "user", "content": "Print my name, Sam Ortiz"}], "privacy": FACTS}
                response = app.post("/reply", json=body, headers={"Authorization": f"Bearer {TOKEN}"})
            finally:
                agent_module.WORKSPACE = old
        events = [(b.split("\n")[0][7:], json.loads(b.split("\n")[1][6:])) for b in response.text.strip().split("\n\n")
                  if b.startswith("event:")]
        names = [e for e, _ in events]
        self.assertEqual(names[-1], "done", events)
        start = next(d for e, d in events if e == "tool.start")
        self.assertEqual(start["args"]["command"], "printf '%s' \"Sam Ortiz\"")
        self.assertIn("Sam Ortiz", next(d for e, d in events if e == "tool.end")["output"])
        self.assertEqual("".join(d["delta"] for e, d in events if e == "text"), "Done, Sam Ortiz.")
        wire = json.dumps(sent)
        self.assertNotIn("Sam Ortiz", wire)
        self.assertIn("{{PERSON_A}}", wire)
        self.assertIn("privacy shield is on", sent[0]["messages"][0]["content"])


class ServiceTests(unittest.TestCase):
    """privacy/server.py, the detector's HTTP API, with a stand-in for OpenAI's model."""

    @classmethod
    def setUpClass(cls):
        os.environ["JAMMY_PRIVACY_NO_APP"] = "1"
        sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "privacy"))
        import server as service  # noqa: PLC0415
        cls.service = service
        sys.path.pop(0)
        del sys.modules["server"]

    def test_detect_returns_spans_once_loaded(self):
        from types import SimpleNamespace as NS

        class Model:
            def redact(self, text):
                return NS(detected_spans=[NS(label="private_person", start=0, end=3, text=text[:3], placeholder="<P>")])

        detector = self.service.Detector(load=Model)
        loading = TestClient(self.service.create_app(detector, start=False))
        self.assertEqual(loading.get("/healthz").status_code, 503)
        self.assertEqual(loading.post("/detect", json={"text": "Sam"}).status_code, 503)
        detector.model = Model()
        self.assertEqual(loading.get("/healthz").status_code, 200)
        self.assertEqual(loading.post("/detect", json={"text": "Sam went"}).json(),
                         {"spans": [{"label": "private_person", "start": 0, "end": 3, "text": "Sam"}], "truncated": False})
        self.assertEqual(loading.post("/detect", json={"text": 3}).status_code, 400)
        detector.model, detector.error = None, "OSError: no space"
        self.assertIn("no space", loading.get("/healthz").text)


if __name__ == "__main__":
    unittest.main()
