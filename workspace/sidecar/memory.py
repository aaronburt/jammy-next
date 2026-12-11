import re
from datetime import datetime, timezone
from pathlib import Path

NAME = re.compile(r"^[a-z0-9][a-z0-9-]{0,63}$")
MAX_CONTENT = 20_000
MAX_DESCRIPTION = 200
INDEX_IN_PROMPT = 6_000
# Memories added to the prompt because they look relevant to the newest message (see `relevant`).
RELEVANT_COUNT = 3
RELEVANT_BUDGET = 4_000
MAX_CHAT_TITLE = 120
# Words too common to say anything about which memory a message needs.
STOPWORDS = frozenset("""
the and for you are can how why who what was not but any all its our out get got let did has had may one two use
new now see way day yes too off own per via say said yet also than that this with from your have just like into
user jammy memory memories chat
about after again also always another because been before being below between both cannot could does doing down during
each even every from have having here into just know like made make many more most much must need never only other
over please really same should show some such tell than that their them then there these they thing think this those
through under until very want were what when where which while will with would your yours you'll i'll it's that's
""".split())


class MemoryRequestError(ValueError):
    ...


def _one_line(text: str, limit: int) -> str:
    text = " ".join(str(text).split())
    return text[:limit]


def _stem(word: str) -> str:
    word = word.removesuffix("'s")
    return word[:-1] if len(word) > 3 and word.endswith("s") and not word.endswith("ss") else word


def _words(text: str) -> set[str]:
    """The words of `text` that can tell memories apart: three letters or more, not common, plurals made singular."""
    return {_stem(w) for w in re.findall(r"[a-z0-9][a-z0-9'-]{2,}", text.lower()) if w not in STOPWORDS} - STOPWORDS


class Memory:
    def __init__(self, root: Path):
        self.root = Path(root)
        self.root.mkdir(parents=True, exist_ok=True)
        self._rebuild()

    def _path(self, name: str) -> Path:
        if not NAME.match(name):
            raise MemoryRequestError("A memory name is lowercase letters, digits and dashes, up to 64 characters, e.g. 'user-preferences'.")
        return self.root / f"{name}.md"

    @staticmethod
    def _front(text: str) -> dict[str, str]:
        """The `key: value` lines of a memory's front matter."""
        fields: dict[str, str] = {}
        if text.startswith("---\n") and "\n---\n" in text:
            for line in text.split("\n---\n", 1)[0].splitlines()[1:]:
                key, sep, value = line.partition(":")
                if sep:
                    fields[key.strip()] = value.strip()
        return fields

    @classmethod
    def _description(cls, text: str) -> str:
        return cls._front(text).get("description", "")

    @staticmethod
    def _body(text: str) -> str:
        return text.split("\n---\n", 1)[1] if text.startswith("---\n") and "\n---\n" in text else text

    def _files(self) -> list[Path]:
        return [p for p in sorted(self.root.glob("*.md"), key=lambda p: p.name) if p.name != "index.md" and NAME.match(p.stem)]

    def _rebuild(self) -> None:
        lines = []
        for path in self._files():
            description = self._description(path.read_text(encoding="utf-8", errors="replace"))
            lines.append(f"- {path.stem}: {description}" if description else f"- {path.stem}")
        body = "\n".join(lines) if lines else "(no memories yet)"
        (self.root / "index.md").write_text("# Memory index\n\n" + body + "\n", encoding="utf-8")

    def index(self) -> str:
        text = (self.root / "index.md").read_text(encoding="utf-8")
        if len(text) > INDEX_IN_PROMPT:
            text = text[:INDEX_IN_PROMPT] + "\n…(index cut; forget memories you no longer need)\n"
        return text

    def save(self, name: str, description: str, content: str, auto: dict | None = None) -> str:
        """Writes a memory. `auto` ({"chat_id", "title"}) marks it as saved by the summary of an idle chat, so the
        Memory tab can say where it came from; any other save (the agent's `remember`, an edit in the tab) clears that."""
        path = self._path(name)
        description = " ".join(description.split())
        if not description or len(description) > MAX_DESCRIPTION:
            raise MemoryRequestError(f"The description is one line of at most {MAX_DESCRIPTION} characters saying when to read this memory.")
        if not content.strip() or len(content) > MAX_CONTENT:
            raise MemoryRequestError(f"The content must not be empty or longer than {MAX_CONTENT} characters. Split it into several memories.")
        existed = path.exists()
        front = [f"description: {description}"]
        if auto:
            front += [
                "saved-by: auto",
                f"chat: {_one_line(auto.get('chat_id', ''), 128)}",
                f"chat-title: {_one_line(auto.get('title', ''), MAX_CHAT_TITLE)}",
                f"saved-at: {datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')}",
            ]
        path.write_text("---\n" + "\n".join(front) + "\n---\n" + content.strip() + "\n", encoding="utf-8")
        self._rebuild()
        return f"{'Updated' if existed else 'Saved'} memory '{name}'."

    def exists(self, name: str) -> bool:
        return self._path(name).exists()

    def read(self, name: str) -> str:
        path = self._path(name)
        if not path.exists():
            raise MemoryRequestError(f"There is no memory called '{name}'. The names are in the memory index.")
        return self._body(path.read_text(encoding="utf-8", errors="replace"))

    def forget(self, name: str) -> str:
        path = self._path(name)
        if not path.exists():
            raise MemoryRequestError(f"There is no memory called '{name}'.")
        path.unlink()
        self._rebuild()
        return f"Forgot memory '{name}'."

    def _entry(self, path: Path, content: bool = False) -> dict:
        text = path.read_text(encoding="utf-8", errors="replace")
        front = self._front(text)
        entry: dict = {
            "name": path.stem,
            "description": front.get("description", ""),
            "size": len(self._body(text).encode()),
            "modified": int(path.stat().st_mtime * 1000),
        }
        if front.get("saved-by") == "auto":
            entry["auto"] = {"chat_id": front.get("chat", ""), "title": front.get("chat-title", ""), "at": front.get("saved-at", "")}
        if content:
            entry["content"] = self._body(text).strip()
        return entry

    def entries(self) -> list[dict]:
        """Every memory for the Memory tab: name, description, size in bytes, modified (ms) and `auto` when an idle
        chat's summary saved it."""
        return [self._entry(path) for path in self._files()]

    def entry(self, name: str) -> dict:
        path = self._path(name)
        if not path.exists():
            raise MemoryRequestError(f"There is no memory called '{name}'.")
        return self._entry(path, content=True)

    def relevant(self, text: str, count: int = RELEVANT_COUNT, budget: int = RELEVANT_BUDGET) -> list[tuple[str, str]]:
        """Up to `count` memories whose words overlap the most with `text`, as (name, content), within `budget`
        characters in all. A word in the name or description counts twice; a memory needs two points to be picked.
        No model call: it runs on every reply."""
        wanted = _words(text)
        if not wanted:
            return []
        scored = []
        for path in self._files():
            raw = path.read_text(encoding="utf-8", errors="replace")
            body = self._body(raw).strip()
            label = _words(path.stem.replace("-", " ") + " " + self._description(raw))
            score = 2 * len(wanted & label) + len(wanted & (_words(body) - label))
            if score >= 2 and body:
                scored.append((-score, path.stem, body))
        picked, left = [], budget
        for _, name, body in sorted(scored)[:count]:
            if left <= 200:
                break
            if len(body) > left:
                body = body[: left - 1] + "…"
            picked.append((name, body))
            left -= len(body)
        return picked
