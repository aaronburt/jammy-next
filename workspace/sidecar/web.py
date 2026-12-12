"""Web search through the self-hosted SearXNG container, and a page reader that fetches a public page and keeps its
main text. Both are read-only, so they need no approval; what they return is untrusted page text."""

import asyncio
import ipaddress
import json
import os
import socket
import re
from typing import Any, Literal
from urllib.parse import parse_qs, urljoin, urlsplit
from xml.etree import ElementTree

import httpx2 as httpx
from pydantic_ai.exceptions import ModelRetry, ToolFailed

from .browser import web_url

# A plain browser's headers: many news sites and CDNs answer 403 to anything that calls itself a bot, and Jammy reads
# a page only because its user asked for it.
USER_AGENT = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0"
HEADERS = {
    "User-Agent": USER_AGENT,
    "Accept": "text/html,application/xhtml+xml,application/xml;q=0.9,text/plain;q=0.8,*/*;q=0.5",
    "Accept-Language": "en-GB,en;q=0.7",
}
MAX_BYTES = 5 * 1024 * 1024
MAX_REDIRECTS = 5
PAGE_CHARS = 12_000
TEXT_TYPES = ("text/plain", "text/markdown", "text/csv", "application/json", "application/xml", "text/xml")
FEED_TYPES = ("application/rss+xml", "application/atom+xml", "application/rdf+xml", "application/feed+json")
HTML_TYPES = ("text/html", "application/xhtml+xml")
TimeRange = Literal["day", "week", "month", "year"]
# Answers that mean "not for robots" rather than "not here": the browser may still get the page.
BLOCKED = (401, 403, 406, 429, 451, 503)
# Less main text than this from an HTML page usually means a JavaScript app, a consent wall or a bot check.
THIN_TEXT = 200
CHALLENGE = re.compile(r"just a moment|enable javascript|verify (that )?you are (a )?human|are you a robot|captcha|"
                       r"access denied|unusual traffic", re.I)
SEARCH_HOSTS = re.compile(r"(^|\.)(google\.[a-z.]+|bing\.com|duckduckgo\.com|search\.yahoo\.com|yandex\.[a-z]+|"
                          r"startpage\.com|ecosia\.org|search\.brave\.com|baidu\.com)$")
NEXT_STEPS = ("Don't stop here: open another result from your search, search again with other words or for another "
              "source on the same story, or try the browser tools.")


class Blocked(ToolFailed):
    """The site refused a plain fetch in a way a real browser may get past."""


def search_query(url: str) -> str | None:
    """The query of a search engine's results page, which read_page answers with web_search instead: those pages
    block fetches, need JavaScript or show a CAPTCHA."""
    try:
        target = urlsplit(url)
    except ValueError:
        return None
    host = (target.hostname or "").lower()
    if not SEARCH_HOSTS.search(host) or host.startswith(("news.google.", "scholar.google.", "maps.google.")):
        return None
    if not re.search(r"/(search|html|s|web)?/?$", target.path or "/"):
        return None
    params = parse_qs(target.query)
    query = next((params[k][0] for k in ("q", "p", "query", "text", "wd") if params.get(k)), "")
    return query.strip() or None


def feed(text: str) -> str | None:
    """An RSS or Atom feed as a readable list of entries, or None when the XML isn't a feed."""
    try:
        root = ElementTree.fromstring(text.encode() if isinstance(text, str) else text)
    except (ElementTree.ParseError, ValueError):
        return None

    def local(tag) -> str:
        return tag.rsplit("}", 1)[-1].lower() if isinstance(tag, str) else ""

    def child(node, *names) -> str:
        for item in node:
            if local(item.tag) in names:
                if local(item.tag) == "link" and item.get("href"):
                    return item.get("href").strip()
                return " ".join("".join(item.itertext()).split())
        return ""

    if local(root.tag) not in ("rss", "feed", "rdf"):
        return None
    entries = [n for n in root.iter() if local(n.tag) in ("item", "entry")]
    channel = next((n for n in root.iter() if local(n.tag) == "channel"), root)
    lines = [f"# {child(channel, 'title')}" if child(channel, "title") else "# Feed"]
    for entry in entries[:60]:
        title, link = child(entry, "title"), child(entry, "link", "guid")
        when = child(entry, "pubdate", "published", "updated", "date")
        summary = re.sub(r"<[^>]+>", " ", child(entry, "description", "summary"))
        summary = " ".join(summary.split())[:300]
        line = f"- [{title or link}]({link})" if link else f"- {title}"
        lines.append(line + (f" ({when})" if when else "") + (f": {summary}" if summary and summary != title else ""))
    if not entries:
        lines.append("(No entries.)")
    return "\n".join(lines)


async def resolve(host: str) -> list[str]:
    infos = await asyncio.get_running_loop().getaddrinfo(host, None, type=socket.SOCK_STREAM)
    return [address[0] for *_, address in infos]


async def public_host(host: str) -> None:
    """Every address the name resolves to must be a public one, so a page can't point the reader at the Docker
    network (jammy, llm) or the LAN."""
    try:
        addresses = await resolve(host)
    except socket.gaierror as error:
        raise ToolFailed(f"Couldn't resolve {host}.") from error
    for address in addresses:
        if not ipaddress.ip_address(address.split("%")[0]).is_global:
            raise ToolFailed(f"{host} points at a private address, so Jammy won't read it.")


def extract(html: str, url: str) -> tuple[str, str]:
    import trafilatura

    text = trafilatura.extract(html, url=url, output_format="markdown", include_links=True, include_tables=True,
                               favor_recall=True) or ""
    if len(text.strip()) < THIN_TEXT:
        # Pages without an article shape (listings, index pages) can still have plenty of plain text.
        plain = trafilatura.html2txt(html) or ""
        if len(plain.strip()) > len(text.strip()):
            text = plain
    meta = trafilatura.extract_metadata(html, default_url=url)
    title = (meta.title if meta and meta.title else "").strip()
    return title, text.strip()


class Web:
    def __init__(self, searxng_url: str | None, transport: httpx.AsyncBaseTransport | None = None,
                 browser: Any = None) -> None:
        self.searxng_url = searxng_url.rstrip("/") if searxng_url else None
        self.transport = transport
        # The chat's Camofox browser (browser.Camofox), when there is one: read_page's fallback.
        self.browser = browser

    @classmethod
    def from_env(cls) -> "Web":
        return cls(os.environ.get("SEARXNG_URL", "").strip() or None)

    def client(self) -> httpx.AsyncClient:
        return httpx.AsyncClient(headers=HEADERS, timeout=httpx.Timeout(20, connect=10),
                                 follow_redirects=False, trust_env=False, transport=self.transport)

    async def search(self, query: str, page: int = 1, time_range: TimeRange | None = None,
                     language: str | None = None, limit: int = 8) -> dict[str, Any]:
        query = " ".join(query.split())
        if not query:
            raise ModelRetry("Give a search query.")
        if self.searxng_url is None:
            raise ToolFailed("Web search is not set up: the workspace has no SEARXNG_URL.")
        params = {"q": query[:400], "format": "json", "pageno": max(1, min(page, 10))}
        if time_range:
            params["time_range"] = time_range
        if language:
            params["language"] = language[:16]
        try:
            async with self.client() as client:
                response = await client.get(self.searxng_url + "/search", params=params)
        except httpx.HTTPError as error:
            raise ToolFailed(f"SearXNG couldn't be reached: {error.__class__.__name__}.") from error
        if response.status_code != 200:
            hint = " Is `json` listed under search.formats in searxng/settings.yml?" if response.status_code == 403 else ""
            raise ToolFailed(f"SearXNG answered {response.status_code}.{hint} {response.text[:300]}".strip())
        try:
            body = response.json()
        except ValueError as error:
            raise ToolFailed("SearXNG didn't return JSON.") from error
        limit = max(1, min(limit, 20))
        results = [
            {key: value for key, value in {
                "title": " ".join(str(r.get("title") or "").split())[:200],
                "url": r.get("url"),
                "snippet": " ".join(str(r.get("content") or "").split())[:400],
                "published": r.get("publishedDate") or None,
            }.items() if value}
            for r in body.get("results", []) if isinstance(r, dict) and isinstance(r.get("url"), str)
        ][:limit]
        out: dict[str, Any] = {"query": query, "page": params["pageno"], "results": results}
        answers = [a.get("answer") if isinstance(a, dict) else a for a in body.get("answers", [])]
        if answers := [str(a)[:500] for a in answers if a]:
            out["answers"] = answers[:3]
        if not results:
            failed = [e[0] for e in body.get("unresponsive_engines", []) if isinstance(e, list) and e]
            out["note"] = ("No results." + (f" These engines failed: {', '.join(failed)}." if failed else "")
                           + " Search again with fewer or different words, or without time_range.")
        return out

    async def fetch(self, url: str) -> tuple[str, str, str]:
        """Returns the final URL, its media type and the decoded body."""
        async with self.client() as client:
            for _ in range(MAX_REDIRECTS + 1):
                web_url(url)
                await public_host(httpx.URL(url).host)
                try:
                    async with client.stream("GET", url) as response:
                        if response.is_redirect and "location" in response.headers:
                            url = urljoin(url, response.headers["location"])
                            continue
                        if response.status_code in BLOCKED:
                            raise Blocked(f"The site answered {response.status_code} for {url}.")
                        if response.status_code >= 400:
                            raise ToolFailed(f"The site answered {response.status_code} for {url}.")
                        media = response.headers.get("content-type", "").split(";")[0].strip().lower()
                        readable = HTML_TYPES + TEXT_TYPES + FEED_TYPES
                        if media and media not in readable and not media.startswith("text/") and not media.endswith(("+xml", "+json")):
                            raise ToolFailed(f"{url} is {media}, not a web page. Download it with the shell instead.")
                        body = bytearray()
                        async for chunk in response.aiter_bytes():
                            body += chunk
                            if len(body) > MAX_BYTES:
                                raise ToolFailed(f"{url} is larger than 5 MB. Download it with the shell instead.")
                        return url, media or "text/html", bytes(body).decode(response.encoding or "utf-8", errors="replace")
                except httpx.TimeoutException as error:
                    raise Blocked(f"{url} took too long to answer.") from error
                except httpx.HTTPError as error:
                    raise ToolFailed(f"Couldn't fetch {url}: {error.__class__.__name__}.") from error
        raise ToolFailed(f"{url} redirected more than {MAX_REDIRECTS} times.")

    async def read(self, url: str, offset: int = 0) -> str:
        url = web_url(url)
        if self.searxng_url is not None and (query := search_query(url)):
            results = await self.search(query)
            return ("read_page doesn't open search engine pages, so here are web_search results for "
                    f"{query!r} instead. Use web_search for searches.\n\n" + json.dumps(results, ensure_ascii=False, indent=1))
        note = None
        try:
            final, media, body = await self.fetch(url)
        except Blocked as error:
            if self.browser is None:
                raise ToolFailed(f"{error} {NEXT_STEPS}") from error
            final, media, body = await self.rendered(url, str(error))
            note = f"{error} Jammy read it in the browser instead."
        except ToolFailed as error:
            raise ToolFailed(f"{error} {NEXT_STEPS}") from error
        if media in HTML_TYPES:
            title, text = await asyncio.to_thread(extract, body, final)
            if self.browser is not None and note is None and (len(text) < THIN_TEXT or CHALLENGE.search(text[:600])):
                try:
                    final, media, body = await self.rendered(final, "")
                except ToolFailed:
                    pass  # Keep what the plain fetch found.
                else:
                    rendered = await asyncio.to_thread(extract, body, final)
                    if len(rendered[1]) > len(text):
                        title, text = rendered
                        note = "The plain fetch found little text, so Jammy read this page in the browser."
            if not text:
                text = "(Jammy found no main text on this page. " + NEXT_STEPS + ")"
        elif (media in FEED_TYPES or "xml" in media) and (items := feed(body)):
            title, text = "", items
        else:
            title, text = "", body.strip()
        offset = max(0, offset)
        part = text[offset:offset + PAGE_CHARS]
        head = [f"Title: {title}" if title else None, f"URL: {final}", note]
        end = offset + len(part)
        if end < len(text):
            head.append(f"Showing characters {offset}-{end} of {len(text)}. Call read_page again with offset={end} for more.")
        return "\n".join(h for h in head if h) + "\n\n" + part

    async def rendered(self, url: str, why: str) -> tuple[str, str, str]:
        """The page as the chat's browser sees it, after JavaScript, for when a plain fetch is refused or thin."""
        try:
            final, html = await self.browser.render(url)
        except ToolFailed as error:
            raise ToolFailed(" ".join(p for p in (why, f"The browser couldn't load it either: {error}", NEXT_STEPS) if p)) from error
        return final, "text/html", html

    def register(self, agent, browser: Any = None) -> None:
        if browser is not None:
            self.browser = browser
        if self.searxng_url is not None:
            self.register_search(agent)

        @agent.tool_plain
        async def read_page(url: str, offset: int = 0) -> str:
            """Fetch a public web page (or an RSS/Atom feed) and return its title and main text as Markdown, with links.
            When the site blocks the fetch or the page needs JavaScript, Jammy reads it in the browser instead, if there
            is one. Long pages come in parts: use the offset the reply gives to read on. Not for search engine pages:
            use web_search.

            Args:
                url: An http or https URL with a public hostname.
                offset: Character offset to continue a long page from.
            """
            return await self.read(url, offset)

    def register_search(self, agent) -> None:
        @agent.tool_plain
        async def web_search(query: str, page: int = 1, time_range: TimeRange | None = None,
                             language: str | None = None, limit: int = 8) -> dict[str, Any]:
            """Search the web and return titles, URLs and snippets. Read a result with read_page before relying on it.

            Args:
                query: What to search for, as you would type it into a search engine.
                page: Result page, from 1.
                time_range: Only results from the last day, week, month or year, for news and anything recent.
                language: A language code such as en or en-GB, when results should be in one language.
                limit: How many results to return (default 8, at most 20).
            """
            return await self.search(query, page, time_range, language, limit)

