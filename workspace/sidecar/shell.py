"""The shell tool: one bash command at a time in the workspace, with a timeout and bounded output."""
import asyncio
import os
import signal

HEAD = 8_000
TAIL = 12_000
MAX_TIMEOUT = 900
# Secrets the sidecar was started with are not handed to commands it runs.
HIDDEN_PREFIXES = ("MODEL_", "WORKSPACE_", "JAMMY_")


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


async def run(command: str, timeout: int, cwd: str) -> str:
    """Run `command` with bash. Returns the combined output and the exit status for the model to read."""
    timeout = max(1, min(int(timeout), MAX_TIMEOUT))
    proc = await asyncio.create_subprocess_exec(
        "bash", "-c", command,
        cwd=cwd, env=command_env(),
        stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.STDOUT,
        start_new_session=True,  # its own process group, so a timeout or a stop takes the children with it
    )
    head = bytearray()
    tail = bytearray()
    total = 0

    async def drain() -> None:
        nonlocal total
        assert proc.stdout is not None
        while chunk := await proc.stdout.read(65536):
            total += len(chunk)
            room = HEAD - len(head)
            if room > 0:
                head.extend(chunk[:room])
                chunk = chunk[room:]
            tail.extend(chunk)
            if len(tail) > TAIL:
                del tail[:-TAIL]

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

    text = head.decode(errors="replace")
    if total > HEAD:
        skipped = total - len(head) - len(tail)
        if skipped > 0:
            text += f"\n…[{skipped} bytes of output omitted]…\n"
        text += tail.decode(errors="replace")
    status = f"[timed out after {timeout}s and was killed]" if timed_out else f"[exit status {proc.returncode}]"
    return f"{text}\n{status}" if text else status
