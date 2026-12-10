# Reply events

The workspace sends UTF-8 server-sent events on `POST /reply`. Each block has one `event: <name>` line, one
`data: <JSON object>` line and a blank line. The workspace can send SSE comments as keepalives.

| Event | JSON fields | Meaning |
| --- | --- | --- |
| `text` | `delta` | Text to append to the reply. |
| `reasoning` | `delta` | Text to append to the thinking panel. |
| `tool.start` | `id`, `tool`, `emoji`, `label`, `args` | A tool call. The short label is ready for display and arguments are an object. |
| `tool.end` | `id`, `ok`, `output`, `truncated`, optional `job_id` | The result of the call with the same ID. `output` is UTF-8 text capped at 16 KiB, with `truncated: true` if any bytes were omitted. A successful background shell launch includes its job ID. |
| `approval` | `id`, `call`, `tool`, `label`, `args`, `level`, `reason` | A tool call is waiting for the user's answer. `call` is the tool call's ID, `args.command` is the full shell command and `level` is `medium` or `high`. The run is paused on this call until the user answers or ten minutes pass. |
| `approval.resolved` | `id`, `choice` | The request with that ID was answered: `choice` is `approved`, `denied` or `expired`. The tool call then ends with `tool.end` (not run unless approved). |
| `error` | `message` | The reply failed. The message includes the provider's error when available. |
| `done` | Empty object | The reply finished successfully. |

Each workspace stream ends with either `done` or `error`. Closing before either event ends the reply with an error.

Jammy keeps a replay log for `GET /api/reply?offset=N`. Each replay record is an SSE `data:` line with a JSON object.
The `start` record carries the workspace HTTP status. Each `data` record carries one whole workspace event in `text`
and elapsed milliseconds in `ms`. For an unsuccessful HTTP response, its body is sent as `text` instead.
Keepalive comments are skipped. Advance the offset by one for every replay record received.

The last replay record has type `done`, `error`, or `stopped` and includes the elapsed milliseconds. When files are
available, a successful `done` record includes the file manifest in `outputs`. An `error` record includes
`code` and `message`.

The page answers an `approval` with `POST /api/reply/approval` (header `X-Jammy-Reply`, body `{"id", "choice"}` where
`choice` is `once` or `deny`). It returns 204 when the answer reached the run, 410 when the request was already answered
or expired (or the reply has ended) and 404 for an unknown reply. The server passes it to the workspace's
`POST /approval`. Open approvals are part of the replay log, so a reloaded page shows the card again until an
`approval.resolved` event for the same ID follows. See [tool-safety.md](tool-safety.md).

`POST /api/complete` still returns one JSON response.

For a background shell job, `GET /api/shell-jobs/<id>` returns its `status`, `command` label, and bounded `output`.
`DELETE /api/shell-jobs/<id>` requests cancellation and returns a fresh snapshot. Both return 404 once the job
is unavailable.

A completed command can have `reply_pending: true` while Jammy writes its update. The next snapshots carry
`reply` or `reply_error` when that call finishes. The workspace generates the update independently of polling.
