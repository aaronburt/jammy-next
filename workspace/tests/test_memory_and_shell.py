import asyncio
import os
import tempfile
import time
import unittest
from pathlib import Path

from sidecar import shell
from sidecar.memory import Memory, MemoryRequestError


class MemoryTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.memory = Memory(Path(self.dir.name))

    def tearDown(self):
        self.dir.cleanup()

    def test_an_empty_memory_says_so(self):
        self.assertIn("(no memories yet)", self.memory.index())

    def test_saving_lists_the_memory_in_the_index_and_recall_returns_its_content(self):
        self.memory.save("user-preferences", "How the user likes answers", "Short answers.\n")
        self.assertIn("- user-preferences: How the user likes answers", self.memory.index())
        self.assertEqual(self.memory.read("user-preferences").strip(), "Short answers.")

    def test_saving_again_updates_and_forgetting_removes(self):
        self.memory.save("note", "first", "one")
        self.assertIn("Updated", self.memory.save("note", "second", "two"))
        self.assertIn("- note: second", self.memory.index())
        self.memory.forget("note")
        self.assertNotIn("note", self.memory.index())
        self.assertFalse((Path(self.dir.name) / "note.md").exists())

    def test_names_cannot_leave_the_folder(self):
        for name in ["../x", "a/b", "A", "", "-x", "x" * 65, "index.md"]:
            with self.assertRaises(MemoryRequestError, msg=name):
                self.memory.save(name, "d", "c")
            with self.assertRaises(MemoryRequestError, msg=name):
                self.memory.read(name)

    def test_bad_descriptions_and_content_are_refused(self):
        with self.assertRaises(MemoryRequestError):
            self.memory.save("a", "", "c")
        with self.assertRaises(MemoryRequestError):
            self.memory.save("a", "x" * 201, "c")
        with self.assertRaises(MemoryRequestError):
            self.memory.save("a", "d", "   ")
        with self.assertRaises(MemoryRequestError):
            self.memory.save("a", "d", "x" * 20_001)

    def test_a_file_added_by_hand_is_indexed_on_the_next_start(self):
        (Path(self.dir.name) / "manual.md").write_text("---\ndescription: by hand\n---\nhello\n")
        self.assertIn("- manual: by hand", Memory(Path(self.dir.name)).index())

    def test_a_long_index_is_cut_for_the_prompt(self):
        for i in range(120):
            self.memory.save(f"memory-{i:03}", "d" * 100, "c")
        self.assertIn("index cut", self.memory.index())


class ShellTests(unittest.IsolatedAsyncioTestCase):
    async def test_output_and_exit_status(self):
        out = await shell.run("echo hi; echo oops >&2; exit 3", 10, "/tmp")
        self.assertIn("hi", out)
        self.assertIn("oops", out)
        self.assertTrue(out.endswith("[exit status 3]"))

    async def test_it_runs_in_the_given_folder_and_cannot_read_stdin(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertIn(os.path.realpath(d), await shell.run("pwd; cat", 10, d))

    async def test_a_command_that_runs_too_long_is_killed_with_its_children(self):
        started = time.monotonic()
        out = await shell.run("sleep 30 & sleep 30", 1, "/tmp")
        self.assertLess(time.monotonic() - started, 5)
        self.assertIn("timed out after 1s", out)

    async def test_big_output_keeps_the_start_and_the_end(self):
        out = await shell.run("seq 1 200000", 20, "/tmp")
        self.assertTrue(out.startswith("1\n2\n"))
        self.assertIn("200000\n", out)
        self.assertIn("omitted", out)
        self.assertLess(len(out), shell.HEAD + shell.TAIL + 200)

    async def test_the_sidecars_secrets_are_not_in_the_commands_environment(self):
        os.environ["MODEL_API_KEY"] = "sk-secret"
        os.environ["WORKSPACE_TOKEN"] = "tok"
        os.environ["CAMOFOX_ACCESS_KEY"] = "browser-secret"
        try:
            out = await shell.run("env", 10, "/tmp")
        finally:
            del os.environ["MODEL_API_KEY"], os.environ["WORKSPACE_TOKEN"], os.environ["CAMOFOX_ACCESS_KEY"]
        self.assertNotIn("sk-secret", out)
        self.assertNotIn("WORKSPACE_TOKEN", out)
        self.assertNotIn("CAMOFOX_ACCESS_KEY", out)

    async def test_stopping_a_reply_kills_the_running_command(self):
        marker = tempfile.mktemp()
        task = asyncio.create_task(shell.run(f"sleep 30 & echo $! > {marker}; wait", 60, "/tmp"))
        for _ in range(50):
            await asyncio.sleep(0.1)
            if os.path.exists(marker) and Path(marker).read_text().strip():
                break
        pid = int(Path(marker).read_text())
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task
        await asyncio.sleep(0.3)
        self.assertFalse(os.path.exists(f"/proc/{pid}") and "sleep" in Path(f"/proc/{pid}/cmdline").read_text())
        os.unlink(marker)


if __name__ == "__main__":
    unittest.main()
