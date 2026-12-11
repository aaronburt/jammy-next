"""Web search through the self-hosted SearXNG container, and a page reader that fetches a public page and keeps its
main text. Both are read-only, so they need no approval; what they return is untrusted page text."""

import asyncio
import ipaddress
import os
import socket
from typing import Any, Literal
from urllib.parse import urljoin

import httpx2 as httpx
from pydantic_ai.exceptions import ModelRetry, ToolFailed

from .browser import web_url

USER_AGENT = "Mozilla/5.0 (compatible; Jammy/1.0; +https://github.com/aaronburt/jammy-next)"
MAX_BYTES = 5 * 1024 * 1024
MAX_REDIRECTS = 5
PAGE_CHARS = 12_000
TEXT_TYPES = ("text/plain", "text/markdown", "text/csv", "application/json", "application/xml", "text/xml")
HTML_TYPES = ("text/html", "application/xhtml+xml")
TimeRange = Literal["day", "week", "month", "year"]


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
    meta = trafilatura.extract_metadata(html, default_url=url)
    title = (meta.title if meta and meta.title else "").strip()
    return title, text.strip()


class Web:
    def __init__(self, searxng_url: str | None, transport: httpx.AsyncBaseTransport | None = None) -> None:
        self.searxng_url = searxng_url.rstrip("/") if searxng_url else None
        self.transport = transport

    @classmethod
    def from_env(cls) -> "Web":
        return cls(os.environ.get("SEARXNG_URL", "").strip() or None)

    def client(self) -> httpx.AsyncClient:
        return httpx.AsyncClient(headers={"User-Agent": USER_AGENT}, timeout=httpx.Timeout(20, connect=10),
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
            out["note"] = "No results." + (f" These engines failed: {', '.join(failed)}." if failed else "")
        return out

    async def fetch(self, url: str) -> tuple[str, str, str]:
        """Returns the final URL, its media type and the decoded body."""
        async with self.client() as client:
            for _ in range(MAX_REDIRECTS + 1):
                web_url(url)
                await public_host(httpx.URL(url).host)
                try:
                    async with client.stream("GET", url, headers={"Accept": "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.5"}) as response:
                        if response.is_redirect and "location" in response.headers:
                            url = urljoin(url, response.headers["location"])
                            continue
                        if response.status_code >= 400:
                            raise ToolFailed(f"The site answered {response.status_code} for {url}.")
                        media = response.headers.get("content-type", "").split(";")[0].strip().lower()
                        if media and media not in HTML_TYPES + TEXT_TYPES and not media.startswith("text/"):
                            raise ToolFailed(f"{url} is {media}, not a web page. Download it with the shell instead.")
                        body = bytearray()
                        async for chunk in response.aiter_bytes():
                            body += chunk
                            if len(body) > MAX_BYTES:
                                raise ToolFailed(f"{url} is larger than 5 MB. Download it with the shell instead.")
                        return url, media or "text/html", bytes(body).decode(response.encoding or "utf-8", errors="replace")
                except httpx.HTTPError as error:
                    raise ToolFailed(f"Couldn't fetch {url}: {error.__class__.__name__}.") from error
        raise ToolFailed(f"{url} redirected more than {MAX_REDIRECTS} times.")

    async def read(self, url: str, offset: int = 0) -> str:
        final, media, body = await self.fetch(web_url(url))
        if media in HTML_TYPES:
            title, text = await asyncio.to_thread(extract, body, final)
            if not text:
                text = "(Jammy found no main text on this page. It may need JavaScript; use the browser tools if they are available.)"
        else:
            title, text = "", body.strip()
        offset = max(0, offset)
        part = text[offset:offset + PAGE_CHARS]
        head = [f"Title: {title}" if title else None, f"URL: {final}"]
        end = offset + len(part)
        if end < len(text):
            head.append(f"Showing characters {offset}-{end} of {len(text)}. Call read_page again with offset={end} for more.")
        return "\n".join(h for h in head if h) + "\n\n" + part

    def register(self, agent) -> None:
        if self.searxng_url is not None:
            self.register_search(agent)

        @agent.tool_plain
        async def read_page(url: str, offset: int = 0) -> str:
            """Fetch a public web page and return its title and main text as Markdown, with links. Long pages come in
            parts: use the offset the reply gives to read on.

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

