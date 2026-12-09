"""Memory: one markdown file per memory in a folder, plus index.md listing them.

The agent reads the index at the start of every turn and opens a memory with `recall` when one looks relevant.
The index is rebuilt from the files after every change, so a file edited by hand shows up on the next change or restart.
"""
import re
from pathlib import Path

NAME = re.compile(r"^[a-z0-9][a-z0-9-]{0,63}$")
MAX_CONTENT = 20_000
MAX_DESCRIPTION = 200
INDEX_IN_PROMPT = 6_000


class MemoryRequestError(ValueError):
    """A bad request from the agent. The message goes back to the model."""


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
    def _description(text: str) -> str:
        if text.startswith("---\n"):
            head = text.split("\n---\n", 1)[0]
            for line in head.splitlines()[1:]:
                if line.startswith("description:"):
                    return line.split(":", 1)[1].strip()
        return ""

    def _rebuild(self) -> None:
        lines = []
        for path in sorted(self.root.glob("*.md"), key=lambda p: p.name):
            if path.name == "index.md" or not NAME.match(path.stem):
                continue
            description = self._description(path.read_text(encoding="utf-8", errors="replace"))
            lines.append(f"- {path.stem}: {description}" if description else f"- {path.stem}")
        body = "\n".join(lines) if lines else "(no memories yet)"
        (self.root / "index.md").write_text("# Memory index\n\n" + body + "\n", encoding="utf-8")

    def index(self) -> str:
        text = (self.root / "index.md").read_text(encoding="utf-8")
        if len(text) > INDEX_IN_PROMPT:
            text = text[:INDEX_IN_PROMPT] + "\n…(index cut; forget memories you no longer need)\n"
        return text

    def save(self, name: str, description: str, content: str) -> str:
        path = self._path(name)
        description = " ".join(description.split())
        if not description or len(description) > MAX_DESCRIPTION:
            raise MemoryRequestError(f"The description is one line of at most {MAX_DESCRIPTION} characters saying when to read this memory.")
        if not content.strip() or len(content) > MAX_CONTENT:
            raise MemoryRequestError(f"The content must not be empty or longer than {MAX_CONTENT} characters. Split it into several memories.")
        existed = path.exists()
        path.write_text(f"---\ndescription: {description}\n---\n{content.strip()}\n", encoding="utf-8")
        self._rebuild()
        return f"{'Updated' if existed else 'Saved'} memory '{name}'."

    def read(self, name: str) -> str:
        path = self._path(name)
        if not path.exists():
            raise MemoryRequestError(f"There is no memory called '{name}'. The names are in the memory index.")
        text = path.read_text(encoding="utf-8", errors="replace")
        return text.split("\n---\n", 1)[1] if text.startswith("---\n") and "\n---\n" in text else text

    def forget(self, name: str) -> str:
        path = self._path(name)
        if not path.exists():
            raise MemoryRequestError(f"There is no memory called '{name}'.")
        path.unlink()
        self._rebuild()
        return f"Forgot memory '{name}'."
