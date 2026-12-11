import asyncio
import json
import os
import urllib.error
import urllib.request
from datetime import datetime, timezone
from typing import Any, Literal
from zoneinfo import ZoneInfo

from pydantic_ai import RunContext
from pydantic_ai.exceptions import ModelRetry, ToolFailed

from .approvals import ToolRefused, guarded


def when(timestamp: int | None, zone: str) -> str:
    if timestamp is None:
        return "never"
    try:
        tz = ZoneInfo(zone)
    except Exception:
        tz = timezone.utc
    return datetime.fromtimestamp(timestamp, tz).strftime("%a %Y-%m-%d %H:%M %Z")


def describe(job: dict[str, Any]) -> str:
    state = "paused" if not job["enabled"] else f"next run {when(job['next_run'], job['timezone'])}"
    last = f", last run {job['last_status']}" if job.get("last_status") else ""
    once = " (once)" if job.get("once") else ""
    return f"{job['name']} [id {job['id']}]: `{job['schedule']}` {job['timezone']}{once}, {state}{last}"


class Scheduler:
    def __init__(self, url: str, token: str) -> None:
        self.url = url.rstrip("/") + "/internal/jobs"
        self.token = token

    @classmethod
    def from_env(cls) -> "Scheduler | None":
        url, token = os.environ.get("JAMMY_URL"), os.environ.get("WORKSPACE_TOKEN")
        return cls(url, token) if url and token else None

    def send(self, method: str, path: str, body: dict[str, Any] | None) -> tuple[int, Any]:
        request = urllib.request.Request(
            self.url + path, method=method, data=json.dumps(body).encode() if body is not None else None,
            headers={"Authorization": f"Bearer {self.token}", "Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=15) as response:
                text = response.read().decode()
                return response.status, json.loads(text) if text else None
        except urllib.error.HTTPError as error:
            try:
                return error.code, json.loads(error.read().decode())
            except ValueError:
                return error.code, None

    async def call(self, method: str, path: str = "", body: dict[str, Any] | None = None) -> Any:
        try:
            status, result = await asyncio.to_thread(self.send, method, path, body)
        except (OSError, ValueError) as error:
            raise ToolFailed("Jammy's scheduler can't be reached right now.") from error
        message = result.get("error", "") if isinstance(result, dict) else ""
        if status == 400:
            raise ModelRetry(message or "The job was refused.")
        if status == 404:
            raise ModelRetry("There is no job with that ID. Use list_jobs to see the IDs.")
        if status >= 400:
            raise ToolFailed(message or f"Jammy's scheduler returned {status}.")
        return result

    def register(self, agent) -> None:
        @agent.tool
        async def schedule_job(
            ctx: RunContext[Any], name: str, schedule: str, prompt: str, timezone: str = "", once: bool = False,
            effort: Literal["auto", "low", "medium", "high"] = "auto",
        ) -> str:
            """Schedule a prompt to run later or on a repeating schedule, as a new unattended conversation.

            Only use this when the user asks for something to happen later or regularly.

            Args:
                name: A short name for the job, one line.
                schedule: Five cron fields (minute hour day-of-month month day-of-week), e.g. '0 9 * * 1-5' for 9:00 on weekdays, or '30 14 12 3 *' for 14:30 on 12 March. Aliases like '@daily' also work.
                prompt: Everything the job needs, written as if to a fresh conversation that cannot ask questions. It does not see this chat, but memory notes still apply.
                timezone: An IANA zone such as 'Europe/London'. Leave empty for Jammy's own time zone, which is the zone to assume when the user names none.
                once: True to run a single time and then switch itself off.
                effort: How hard the job should think. Leave it on auto unless the user asks.
            """
            body: dict[str, Any] = {"name": name, "schedule": schedule, "prompt": prompt, "once": once, "effort": effort}
            try:
                await guarded(ctx, "schedule_job", f"{name} ({schedule})", body)
            except ToolRefused as e:
                return str(e)
            if timezone:
                body["timezone"] = timezone
            return "Scheduled. " + describe(await self.call("POST", body=body))

        @agent.tool_plain
        async def list_jobs() -> str:
            """List scheduled jobs with their IDs, schedules and next run times."""
            jobs = (await self.call("GET"))["jobs"]
            return "\n".join(describe(job) for job in jobs) or "There are no scheduled jobs."

        @agent.tool
        async def cancel_job(ctx: RunContext[Any], job_id: str) -> str:
            """Delete a scheduled job, and its saved results, for good.

            Args:
                job_id: The job's ID from list_jobs.
            """
            try:
                await guarded(ctx, "cancel_job", job_id, {"job_id": job_id})
            except ToolRefused as e:
                return str(e)
            await self.call("DELETE", "/" + job_id)
            return "Job cancelled."
