import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import httpx2 as httpx
from pydantic_ai.exceptions import ModelRetry, ToolFailed

from sidecar import agent as agent_module
from sidecar.agent import build_agent, stream_reply
from sidecar.memory import Memory
from sidecar.web import Web
from tests.test_agent import frames, scripted

ARTICLE = """<!doctype html><html><head><title>Kettle guide</title></head><body>
<nav><a href="/">Home</a> <a href="/shop">Shop</a></nav>
<article><h1>Kettle guide</h1>
<p>A kettle boils water. This paragraph is long enough for the extractor to treat it as the main text of the page,
which is what Jammy keeps when it reads a page for the model.</p>
<p>Descale it every month in hard water areas, with citric acid or vinegar, and rinse it twice before using it again.</p>
</article><footer>Cookie banner and copyright</footer></body></html>"""

SEARCH = {
    "query": "kettle",
    "results": [
        {"title": "Kettle  guide", "url": "https://example.org/kettle", "content": "How to descale.\n A kettle.",
         "engine": "duckduckgo", "publishedDate": None},
        {"title": "Kettles", "url": "https://example.com/k", "content": "", "engines": ["mojeek"]},
        {"title": "no url"},
    ],
    "answers": [{"answer": "A kettle heats water."}],
    "unresponsive_engines": [],
}


def public():
    return ["93.184.215.14"]


def private():
    return ["10.0.0.5", "93.184.215.14"]


class WebTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.requests = []

    def web(self, handler, url="http://searxng:8080"):
        def record(request):
            self.requests.append(request)
            return handler(request)
        return Web(url, transport=httpx.MockTransport(record))

    def resolve(self, fake):
        async def addresses(host):
            return fake(host)
        patcher = mock.patch("sidecar.web.resolve", addresses)
        patcher.start()
        self.addCleanup(patcher.stop)

    async def test_search_asks_searxng_for_json_and_keeps_titles_urls_and_snippets(self):
        web = self.web(lambda r: httpx.Response(200, json=SEARCH))
        out = await web.search("  kettle\nguide ", time_range="week", language="en-GB", limit=5)
        params = self.requests[0].url.params
        self.assertEqual(str(self.requests[0].url).split("?")[0], "http://searxng:8080/search")
        self.assertEqual((params["q"], params["format"], params["time_range"], params["language"]),
                         ("kettle guide", "json", "week", "en-GB"))
        self.assertEqual(out["results"], [
            {"title": "Kettle guide", "url": "https://example.org/kettle", "snippet": "How to descale. A kettle."},
            {"title": "Kettles", "url": "https://example.com/k"},
        ])
        self.assertEqual(out["answers"], ["A kettle heats water."])

    async def test_empty_results_name_the_engines_that_failed(self):
        body = {"results": [], "unresponsive_engines": [["duckduckgo", "CAPTCHA"], ["mojeek", "timeout"]]}
        out = await self.web(lambda r: httpx.Response(200, json=body)).search("kettle")
        self.assertEqual(out["note"], "No results. These engines failed: duckduckgo, mojeek.")

    async def test_searxng_errors_are_shown_as_they_came(self):
        with self.assertRaisesRegex(ToolFailed, "403.*search.formats"):
            await self.web(lambda r: httpx.Response(403, text="Forbidden")).search("kettle")

        def down(request):
            raise httpx.ConnectError("refused")
        with self.assertRaisesRegex(ToolFailed, "couldn't be reached"):
            await self.web(down).search("kettle")
        with self.assertRaises(ModelRetry):
            await self.web(down).search("   ")

    async def test_read_page_keeps_the_main_text_and_title(self):
        self.resolve(lambda host: public())
        web = self.web(lambda r: httpx.Response(200, html=ARTICLE))
        text = await web.read("https://example.org/kettle")
        self.assertTrue(text.startswith("Title: Kettle guide\nURL: https://example.org/kettle\n\n"), text)
        self.assertIn("Descale it every month", text)
        self.assertNotIn("Cookie banner", text)

    async def test_long_pages_come_in_parts(self):
        self.resolve(lambda host: public())
        body = "x" * 30_000
        web = self.web(lambda r: httpx.Response(200, text=body, headers={"content-type": "text/plain"}))
        first = await web.read("https://example.org/big.txt")
        self.assertIn("Call read_page again with offset=12000", first)
        last = await web.read("https://example.org/big.txt", offset=24_000)
        self.assertNotIn("offset=", last.split("\n\n")[0])
        self.assertEqual(last.split("\n\n", 1)[1], "x" * 6_000)

    async def test_read_page_refuses_private_hosts_and_redirects_to_them(self):
        for url in ("http://jammy:8080/api/chats", "http://127.0.0.1/", "file:///etc/passwd", "http://llm.internal/"):
            with self.subTest(url=url), self.assertRaises(ModelRetry):
                await self.web(lambda r: httpx.Response(200)).read(url)

        self.resolve(lambda host: private() if host == "rebind.example.net" else public())
        with self.assertRaisesRegex(ToolFailed, "private address"):
            await self.web(lambda r: httpx.Response(200, html=ARTICLE)).read("https://rebind.example.net/")

        def redirect(request):
            if request.url.host == "example.org":
                return httpx.Response(302, headers={"location": "https://rebind.example.net/admin"})
            return httpx.Response(200, html=ARTICLE)
        with self.assertRaisesRegex(ToolFailed, "private address"):
            await self.web(redirect).read("https://example.org/")
        self.assertEqual([r.url.host for r in self.requests], ["example.org"])

    async def test_binary_files_are_left_to_the_shell(self):
        self.resolve(lambda host: public())
        web = self.web(lambda r: httpx.Response(200, content=b"%PDF", headers={"content-type": "application/pdf"}))
        with self.assertRaisesRegex(ToolFailed, "application/pdf.*shell"):
            await web.read("https://example.org/a.pdf")


class WebAgentTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.dir.name))
        self.addCleanup(self.dir.cleanup)

    async def test_search_is_only_offered_when_searxng_is_set_up(self):
        model, seen = scripted("Hi.")
        agent = build_agent(model, web=Web("http://searxng:8080"))
        [f async for f in stream_reply(agent, self.memory, [{"role": "user", "content": "hi"}])]
        names = {tool.name for tool in seen[0][1].function_tools}
        self.assertTrue({"web_search", "read_page"} <= names)
        self.assertIn("Use `web_search`", seen[0][1].instructions)

        model, seen = scripted("Hi.")
        agent = build_agent(model, web=Web(None))
        [f async for f in stream_reply(agent, self.memory, [{"role": "user", "content": "hi"}])]
        names = {tool.name for tool in seen[0][1].function_tools}
        self.assertIn("read_page", names)
        self.assertNotIn("web_search", names)
        self.assertNotIn("web_search", seen[0][1].instructions)

    async def test_a_search_shows_as_a_tool_card_with_the_query(self):
        web = Web("http://searxng:8080", transport=httpx.MockTransport(lambda r: httpx.Response(200, json=SEARCH)))
        model, seen = scripted(("web_search", {"query": "kettle descaling"}), "Use citric acid.")
        out = frames("".join([f async for f in stream_reply(build_agent(model, web=web), self.memory,
                                                            [{"role": "user", "content": "how do I descale"}])]))
        start = next(data for event, data in out if event == "tool.start")
        end = next(data for event, data in out if event == "tool.end")
        self.assertEqual((start["tool"], start["emoji"], start["label"]), ("web_search", "🔎", "kettle descaling"))
        self.assertTrue(end["ok"])
        self.assertEqual(json.loads(end["output"])["results"][0]["url"], "https://example.org/kettle")
        self.assertEqual(out[-1], ("done", {}))

    def test_the_server_gives_every_reply_the_web_tools(self):
        """Chats, scheduled jobs and Discord replies all go through /reply, which builds the agent with Web.from_env."""
        with mock.patch.dict("os.environ", {"SEARXNG_URL": "http://searxng:8080/"}):
            self.assertEqual(Web.from_env().searxng_url, "http://searxng:8080")
        with mock.patch.dict("os.environ", {"SEARXNG_URL": ""}):
            self.assertIsNone(Web.from_env().searxng_url)
        source = Path(agent_module.__file__).with_name("server.py").read_text()
        self.assertIn("web=Web.from_env()", source)


if __name__ == "__main__":
    unittest.main()
