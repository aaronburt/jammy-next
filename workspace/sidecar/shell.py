"""The shell tool: one bash command at a time in the workspace, with a timeout and bounded output."""
import asyncio
import os
import signal
from collections.abc import Awaitable, Callable
from contextvars import Context
from uuid import uuid4

HEAD = 8_000
TAIL = 12_000
MAX_TIMEOUT = 900
MAX_ACTIVE_JOBS = 8
MAX_JOBS = 64
JobCallback = Callable[[str, str], Awaitable[str]]
# Secrets the sidecar was started with are not handed to commands it runs.
HIDDEN_PREFIXES = ("MODEL_", "WORKSPACE_", "JAMMY_", "CAMOFOX_")


def command_env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith(HIDDEN_PREFIXES)}
    env["TERM"] = "dumb"
    env["DEBIAN_FRONTEND"] = "noninteractive"
    return env


def _kill(proc: asyncio.subprocess.Process) -> None:
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


class ShellOutput:
    def __init__(self) -> None:
        self.head = bytearray()
        self.tail = bytearray()
        self.total = 0
        self.status = "running"

    def append(self, chunk: bytes) -> None:
        self.total += len(chunk)
        room = HEAD - len(self.head)
        self.head.extend(chunk[:room])
        self.tail.extend(chunk[room:])
        if len(self.tail) > TAIL:
            del self.tail[:-TAIL]

    def text(self) -> str:
        skipped = self.total - len(self.head) - len(self.tail)
        if skipped:
            mark = f"\n…[{skipped} bytes of output omitted]…\n"
            return self.head.decode(errors="replace") + mark + self.tail.decode(errors="replace")
        return (self.head + self.tail).decode(errors="replace")


async def run(command: str, timeout: int, cwd: str, output: ShellOutput | None = None) -> str:
    """Run `command` with bash. Returns the combined output and the exit status for the model to read."""
    timeout = max(1, min(int(timeout), MAX_TIMEOUT))
    proc = await asyncio.create_subprocess_exec(
        "bash", "-c", command,
        cwd=cwd, env=command_env(),
        stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.STDOUT,
        start_new_session=True,  # its own process group, so a timeout or a stop takes the children with it
    )
    output = output if output is not None else ShellOutput()

    async def drain() -> None:
        assert proc.stdout is not None
        while chunk := await proc.stdout.read(65536):
            output.append(chunk)

    timed_out = False
    try:
        try:
            await asyncio.wait_for(drain(), timeout)
        except asyncio.TimeoutError:
            timed_out = True
            _kill(proc)
        await proc.wait()
    finally:
        _kill(proc)  # also runs when the reply is stopped

    output.status = "timed_out" if timed_out else ("succeeded" if proc.returncode == 0 else "failed")
    text = output.text()
    status = f"[timed out after {timeout}s and was killed]" if timed_out else f"[exit status {proc.returncode}]"
    return f"{text}\n{status}" if text else status


class ShellJob:
    def __init__(self, job_id: str, command: str, timeout: int, cwd: str, callback: JobCallback | None) -> None:
        self.command = " ".join(command.split())[:160]
        self.output = ShellOutput()
        self.result: str | None = None
        self.reply: str | None = None
        self.reply_error: str | None = None
        self.task = asyncio.create_task(self.execute(job_id, command, timeout, cwd, callback), context=Context())

    async def execute(self, job_id: str, command: str, timeout: int, cwd: str, callback: JobCallback | None) -> None:
        try:
            self.result = await run(command, timeout, cwd, self.output)
        except Exception as error:
            self.output.status = "failed"
            self.result = f"Shell job failed: {error}"
        if callback is not None:
            try:
                self.reply = await callback(job_id, self.result)
            except Exception as error:
                self.reply_error = str(error)[:2000]

    def cancel(self) -> None:
        if self.result is None and not self.task.done() and not self.task.cancelling():
            self.task.cancel()

    def view(self) -> dict[str, str | bool]:
        if self.task.cancelled():
            return {"status": "cancelled", "output": self.output.text(), "command": self.command}
        if self.result is not None:
            result: dict[str, str | bool] = {
                "status": self.output.status,
                "output": self.result,
                "command": self.command,
                "reply_pending": not self.task.done(),
            }
            if self.reply is not None:
                result["reply"] = self.reply
            if self.reply_error is not None:
                result["reply_error"] = self.reply_error
            return result
        return {
            "status": "cancelling" if self.task.cancelling() else "running",
            "output": self.output.text(),
            "command": self.command,
        }


class ShellJobs:
    def __init__(self) -> None:
        self.jobs: dict[str, ShellJob] = {}

    def start(self, command: str, timeout: int, cwd: str, callback: JobCallback | None = None) -> str:
        if sum(not job.task.done() for job in self.jobs.values()) >= MAX_ACTIVE_JOBS:
            raise ValueError("Too many background shell jobs are running.")
        if len(self.jobs) >= MAX_JOBS:
            oldest = next(job_id for job_id, job in self.jobs.items() if job.task.done())
            del self.jobs[oldest]
        job_id = uuid4().hex
        self.jobs[job_id] = ShellJob(job_id, command, timeout, cwd, callback)
        return job_id

    async def close(self) -> None:
        for job in self.jobs.values():
            if not job.task.done() and not job.task.cancelling():
                job.task.cancel()
        await asyncio.gather(*(job.task for job in self.jobs.values()), return_exceptions=True)
