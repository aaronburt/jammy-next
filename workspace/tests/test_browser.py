import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import AsyncMock

from pydantic_ai import BinaryContent
from pydantic_ai.exceptions import ModelRetry, ToolFailed

from sidecar.agent import build_agent, stream_reply
from sidecar.browser import Camofox, web_url
from sidecar.memory import Memory
from tests.test_agent import frames, scripted


class BrowserTests(unittest.IsolatedAsyncioTestCase):
    def test_only_public_web_url_syntax_is_accepted(self):
        self.assertEqual(web_url("https://example.org/docs"), "https://example.org/docs")
        for url in ("file:///etc/passwd", "@google_search", "http://127.0.0.1", "http://workspace",
                    "http://private.local", "https://user@example.org", "https://example.org:9000"):
            with self.subTest(url=url), self.assertRaises(ModelRetry):
                web_url(url)

    async def test_dispatched_tools_have_a_small_surface_and_save_a_png(self):
        screenshot = b"\x89PNG\r\n\x1a\n"
        browser = Camofox("http://camofox:9377", "secret", "test", None)
        browser.client = AsyncMock()
        browser.client.direct_call_tool.side_effect = [
            {"tabId": "tab-1"},
            [{"snapshot": "- link [ref=e1]", "hasMore": False}, BinaryContent(data=screenshot, media_type="image/png")],
            {"ok": True},
            {"ok": True},
            BinaryContent(data=screenshot, media_type="image/png"),
            BinaryContent(data=screenshot, media_type="image/png"),
        ]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            browser.output_dir = path / "output"
            browser.scratch_dir = path / "scratch"
            memory = Memory(path / "memory")
            model, seen = scripted(
                ("browser_open", {"url": "https://example.org"}),
                ("browser_read", {"tab_id": "tab-1"}),
                ("browser_click", {"tab_id": "tab-1", "ref": "e1"}),
                ("browser_click", {"tab_id": "tab-1", "ref": "e2", "role": "button"}),
                ("browser_screenshot", {"tab_id": "tab-1"}),
                ("browser_screenshot", {"tab_id": "tab-1", "deliver": True}),
                "Screenshot saved.",
            )
            agent = build_agent(model, browser=browser)
            out = frames("".join([event async for event in stream_reply(agent, memory, [{"role": "user", "content": "Browse"}])]))
            tool_names = {tool.name for tool in seen[0][1].function_tools if tool.name.startswith("browser_")}
            self.assertEqual(tool_names, {"browser_open", "browser_read", "browser_click", "browser_navigate",
                                          "browser_screenshot", "browser_tabs", "browser_close"})
            calls = browser.client.direct_call_tool.await_args_list
            self.assertEqual(calls[2].args, ("camofox_click", {"tabId": "tab-1", "ref": "e1", "expected_role": "link"}))
            self.assertEqual(calls[3].args, ("camofox_click", {"tabId": "tab-1", "ref": "e2", "expected_role": "button"}))
            result = [data for event, data in out if event == "tool.end"]
            self.assertEqual(json.loads(result[1]["output"])["snapshot"], "- link [ref=e1]")
            # Only the call with deliver=true lands in the generated-file folder that Jammy attaches to the reply.
            self.assertEqual([f.read_bytes() for f in browser.output_dir.glob("screenshot-*.png")], [screenshot])
            self.assertEqual([f.read_bytes() for f in browser.scratch_dir.glob("screenshot-*.png")], [screenshot])
            self.assertEqual(out[-1], ("done", {}))

    async def test_a_missing_browser_is_reported_without_exposing_the_backend_error(self):
        browser = Camofox("http://camofox:9377", "secret", "test", None)
        browser.client = AsyncMock()
        browser.client.direct_call_tool.side_effect = OSError("internal diagnostic")
        with self.assertRaisesRegex(ToolFailed, "Camofox is unavailable"):
            await browser.call("list_tabs")
