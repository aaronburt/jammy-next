import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import AsyncMock

from pydantic_ai import BinaryContent
from pydantic_ai.exceptions import ModelRetry, ToolFailed

from sidecar.agent import build_agent, stream_reply
from collections import deque

from sidecar.browser import BrowserMonitor, Camofox, web_url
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
            self.assertEqual([f.read_bytes() for f in browser.output_dir.glob("screenshot-*.png")], [screenshot])
            self.assertEqual([f.read_bytes() for f in browser.scratch_dir.glob("screenshot-*.png")], [screenshot])
            self.assertEqual(out[-1], ("done", {}))

    async def test_a_missing_browser_is_reported_without_exposing_the_backend_error(self):
        browser = Camofox("http://camofox:9377", "secret", "test", None)
        browser.client = AsyncMock()
        browser.client.direct_call_tool.side_effect = OSError("internal diagnostic")
        with self.assertRaisesRegex(ToolFailed, "Camofox is unavailable"):
            await browser.call("list_tabs")


class BrowserMonitorTests(unittest.IsolatedAsyncioTestCase):
    def status(self, boot="a", restarts=(), previous=None, started=1_000):
        return {"boot": boot, "startedAt": started, "previous": previous, "restarts": list(restarts)}

    def test_restarts_are_recorded_and_outages_reported(self):
        monitor = BrowserMonitor("http://camofox:9377", "secret")
        self.assertEqual(monitor.view()["state"], "unknown")
        monitor.observe(self.status(previous={"at": 1, "reason": "old"}))
        self.assertEqual((monitor.view()["state"], monitor.events), ("ok", deque(maxlen=20)))
        monitor.observe(self.status(restarts=[{"at": 2_000, "reason": "health probe failed"}]))
        monitor.observe(None, now=3_000)
        monitor.observe(None, now=4_000)
        self.assertEqual((monitor.view()["state"], monitor.view()["down_since"]), ("down", 3_000))
        self.assertIn("since 00:00 UTC", monitor.unavailable())
        monitor.observe(self.status(boot="b", started=5_000, previous={"at": 4_500, "reason": "Watchdog restarted it."}))
        self.assertEqual(monitor.view()["state"], "ok")
        self.assertEqual(list(monitor.events), [
            {"at": 2_000, "text": "Camofox restarted its browser (health probe failed)."},
            {"at": 5_000, "text": "Watchdog restarted it."},
        ])
        self.assertEqual(monitor.generation, 2)

    async def test_a_chat_that_used_the_browser_is_told_once_that_its_tabs_are_gone(self):
        monitor = BrowserMonitor("http://camofox:9377", "secret")
        monitor.observe(self.status())
        browser = Camofox("http://camofox:9377", "secret", "chat-1", None, monitor)
        other = Camofox("http://camofox:9377", "secret", "chat-2", None, monitor)
        browser.client = AsyncMock()
        other.client = AsyncMock()
        browser.client.direct_call_tool.side_effect = [{"tabs": []}, {"tabs": []}, ToolFailed("Tab not found"), "ok"]
        other.client.direct_call_tool.return_value = {"tabs": []}
        self.assertEqual(await browser.call("list_tabs"), {"tabs": []})
        monitor.observe(self.status(boot="b", previous={"at": 1, "reason": "Camofox stopped responding."}))
        self.assertEqual(await other.call("list_tabs"), {"tabs": []})
        result = await browser.call("list_tabs")
        self.assertIn("browser restarted", result[0])
        self.assertIn("Camofox stopped responding.", result[0])
        self.assertEqual(result[1], {"tabs": []})
        monitor.observe(self.status(boot="b", restarts=[{"at": 9, "reason": "health probe failed"}]))
        with self.assertRaisesRegex(ToolFailed, "(?s)tabs? was closed.*Tab not found"):
            await browser.call("snapshot", tabId="tab-1")
        self.assertEqual(await browser.call("list_tabs"), "ok")

    async def test_the_status_route_needs_the_key(self):
        monitor = BrowserMonitor("http://camofox:9377/", "secret")
        client = AsyncMock()
        client.get.return_value = type("R", (), {"status_code": 200, "json": lambda self: {"boot": "x", "restarts": []}})()
        await monitor.check(client)
        client.get.assert_awaited_with("http://camofox:9377/jammy/status", headers={"Authorization": "Bearer secret"})
        self.assertEqual(monitor.boot, "x")
        client.get.side_effect = OSError("down")
        await monitor.check(client)
        self.assertEqual(monitor.view()["state"], "down")
