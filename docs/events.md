# Reply events

The workspace sends UTF-8 server-sent events on `POST /reply`. Each block has one `event: <name>` line, one
`data: <JSON object>` line and a blank line. The workspace can send SSE comments as keepalives.

| Event | JSON fields | Meaning |
| --- | --- | --- |
| `route` | `route`, `model`, `change`, optional `error`, `effort`, `reason`, `from` and `said` | Sent first when the router is on and the server asked for it: `route: true` on the chat's first reply (`change: first`), or `reroute: {route}` with the routed `model` on a later one. `model` answers this reply and the chat's later ones; `route` is the route's name, or null when the router failed and `MODEL_NAME` answers (then `error` says why). On a later reply `change` is `up` when the newest message moved the chat to a higher route (`from` is the route it left) or `stay` when it stays (`said` is the route the router named, or `error` says why the check failed). No event when the chat is already on the top route. `reason` is the router's short reason. The server keeps it on the reply as `routed`. `effort` (low, medium or high) is the router's pick, sent only when the request had `effort_auto` (on `up`, only when higher than before); the server keeps it while effort stays on Auto. |
| `effort` | `from`, `to`, `reason` | The agent raised its own reasoning effort with `raise_effort` (only with `effort_auto`, up only, at most `EFFORT_MAX`). It applies from the agent's next model request. The server keeps it on the reply as `raised` (a list) and later replies on Auto use the chat's highest effort. |
| `model` | `model`, optional `effort` | Sent before the reply's text: the model that answers it, after any routing (or the router's fallback to `MODEL_NAME`), and the reasoning effort it was sent with. The server keeps it on the reply as `by` and the page shows it as a small label under the reply. Replies from before this event have no `by` and no label. |
| `text` | `delta` | Text to append to the reply. |
| `reasoning` | `delta` | Text to append to the thinking panel. |
| `tool.start` | `id`, `tool`, `emoji`, `label`, `args` | A tool call. The short label is ready for display and arguments are an object. |
| `tool.end` | `id`, `ok`, `output`, `truncated`, optional `job_id` | The result of the call with the same ID. `output` is UTF-8 text capped at 16 KiB, with `truncated: true` if any bytes were omitted. A successful background shell launch includes its job ID. |
| `risk` | `id`, `level`, `reason`, `source`, `ask`, `decision`, `suggestion` | Sent before a shell call (or an MCP call from a server that asks when the check flags it) runs while the risk check is on. `id` is the tool call's ID, `level` is `low`, `medium` or `high`, `source` is `rules`, `model` or `error` (the classifier failed, so the call is held or blocked). `decision` is `allowed`, `blocked` (Auto stopped it; the tool then ends with the reason and the safer way) or `ask` (it waits for approval, and `ask` is true). `suggestion` is a safer way to do the same job for a medium or high rating, or empty. It can arrive just before the call's `tool.start`. |
| `approval` | `id`, `call`, `tool`, `label`, `args`, `level`, `reason` (and `server` for MCP tools) | A tool call is waiting for the user's answer. `call` is the tool call's ID. For `shell`, `args.command` is the full shell command and `level` is `medium` or `high`. For an MCP tool (`tool` is `mcp_<server>_<tool>`), `server` is the server's name, `label` the server's own tool name, `args` the call's arguments, and `level` is null when the server asks before every call. The run is paused on this call until the user answers or ten minutes pass. |
| `approval` (privacy) | `id`, `call`, `tool: "privacy"`, `label`, `kind`, `source`, `reason` | The privacy shield found a detail in the newest message it doesn't know yet (`label` is the detail, `kind` such as `EMAIL` or `PERSON`, `source` is `rules` or `model`). Answered with `choice` `hide` or `allow`. Sent before the reply starts. See [privacy-shield.md](privacy-shield.md). |
| `privacy` | `hidden`, `error`? | What the shield hid in the newest message, by placeholder label, and why its local detector couldn't check it, if it couldn't. Kept on the reply as `shield`. |
| `privacy.learn` | `action`, `value`, `label`?, `scope`? | What to remember from a privacy card. The server keeps it in its own database and doesn't pass it on to the page. |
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

The page starts a reply with `POST /api/reply` (header `X-Jammy-Reply`, a fresh 32-hex id), sending
`{chat_id, message_id, model?, effort?}`: the stored chat, the assistant message that waits for the reply (the
message carries the same id in `reply`), an optional model and an optional reasoning `effort` (`low`, `medium` or
`high`; without it effort is Auto). Older pages send `level` (`quick`, `deep` or `critical`), read as low, medium and
high. On Auto the server sends `effort_auto: true` and the chat's highest effort from the router (`routed.effort`) or the agent (`raised[].to`), or medium.
The server sends the effort to the workspace as `reasoning_effort`, and the workspace sends it to the proxy as is. The page saves the chat first; the server
builds the model request from it (`server/src/request.rs`) and answers 409 with an `error` if the chat or message
isn't stored or an attachment of the last turn is missing. When the reply ends, the server waits 15 seconds for the page to save the finished
message; if the stored message still carries the reply's id after that, the server rebuilds the message from the replay
log, the way the page would, and writes it into the chat itself. So a reply finished with no browser open is saved.

A reply to a Discord message carries `"channel": "discord"` in the workspace request. Only the server sets it (it
builds every request), and the workspace then follows the Discord rules in [tool-safety.md](tool-safety.md#discord).
Under those rules an `approval` can also come from one of Jammy's own tools (`recall`, `remember`, `forget`,
`schedule_job`, `cancel_job`), with `label` naming what it acts on, `args` its arguments and `level` null.

The page answers an `approval` with `POST /api/reply/approval` (header `X-Jammy-Reply`, body `{"id", "choice"}` where
`choice` is `once` or `deny`, or `hide` or `allow` for a privacy card). It returns 204 when the answer reached the run, 410 when the request was already answered
or expired (or the reply has ended) and 404 for an unknown reply. The server passes it to the workspace's
`POST /approval`. Open approvals are part of the replay log, so a reloaded page shows the card again until an
`approval.resolved` event for the same ID follows. See [tool-safety.md](tool-safety.md).

`GET /api/safety` returns the shell check's `mode` (`auto`, `approval` or `off`), whether it was chosen (`setting`) or is the `.env`
`default`, `ask_at`, the classifier `model` and whether the choice can be saved (`can_save`). `PUT /api/safety` with
`{"mode": "auto" | "approval" | "off" | "default"}` saves the choice in the server's database. The server adds it to every reply it
starts, as `shell_risk`, and drops any `shell_risk` the page sent.

`GET /api/mcp` lists the MCP servers (`servers`, `can_save`). Each has `id`, `name`, `slug`, `prefix`, `transport`
(`http`, `sse` or `stdio`), `url`, `command`, `headers` and `env` (names only, as `{"name", "set": true}`), `approval`
(`risky`, `always` or `never`), `enabled`, `disabled_tools`, and the last test's `tools`, `checked` and `error`.
`POST /api/mcp` adds one and `PATCH /api/mcp/<id>` changes the fields it is sent; `headers` and `env` are lists of
`{"name", "value"}`, where a missing value keeps the stored one and a name left out is removed. `DELETE /api/mcp/<id>`
removes one. `POST /api/mcp/<id>/test` asks the workspace (`POST /mcp/test`) to connect and list the tools, and keeps the
result. The server adds the enabled servers, secrets included, to every reply it starts as `mcp_servers`, and drops any
`mcp_servers` the page sent.

`POST /api/complete` still returns one JSON response. It takes `messages` and an optional `model` and
`reasoning_effort`.

`GET /api/models` returns what the model picker offers: `default` (`MODEL_NAME`) and `models`, the names the LiteLLM
proxy lists at `GET /v1/models` (wildcard routes such as `*` left out, and only those matching `MODELS_ALLOW` when it is set). When the proxy fails, `models` is empty and
`error` carries its message as it came. With auto routing on it also has `router`: `{"model", "routes": [{"name", "model"}]}`.

`GET /api/routing` counts the routing log (`server/src/routing.rs`): `day`, `week` and `all` each hold `replies` and
the number of `route` (a chat's first route), `fallback` (the router failed), `check` (a later check kept the route),
`reroute` (moved up) and `effort` (the agent raised its effort) entries; `recent` lists the latest 30 as
`{at, chat, kind, from, to, reason}`. 503 without `JAMMY_DATA_DIR`.

`GET /api/models/favourites` returns `{"favourites": [...]}`, the models starred in the picker. `PUT` the same shape
to replace the list. It is kept in the server's database, so every device shows the same short list.

For a background shell job, `GET /api/shell-jobs/<id>` returns its `status`, `command` label, and bounded `output`.
`DELETE /api/shell-jobs/<id>` requests cancellation and returns a fresh snapshot. Both return 404 once the job
is unavailable.

A completed command can have `reply_pending: true` while Jammy writes its update. The next snapshots carry
`reply` or `reply_error` when that call finishes. The workspace generates the update independently of polling.

## Scheduled jobs

Jobs are stored by the `jammy` server (SQLite, `JAMMY_DATA_DIR/jammy.db`) and run by its scheduler. A job is a name, a
five-field cron `schedule`, a `timezone` (an IANA name; `JAMMY_TIMEZONE` or `TZ` when omitted), a `prompt`, a thinking
`effort` (`auto`, `low`, `medium` or `high`; the older `level` names quick, deep and critical still work) and optional `once` and `enabled` flags.

A run sends the prompt to the workspace's `POST /reply` like any reply, with `"job": true` in the request. The sidecar
leaves out the job tools for a request like that, so a job can't create jobs. The server reads the same events as the
page does and keeps the answer (tool calls are written into it as the page writes them), an error if there was one, and
the generated-file manifest. A run is `running`, then `ok`, `error` or `stopped`; the last 20 runs per job are kept.

The page uses `/api/jobs`; the agent's tools use the same routes at `/internal/jobs`, which also need
`Authorization: Bearer <WORKSPACE_TOKEN>`. The workspace reaches the server at `JAMMY_URL` (`http://jammy:8080`).

| Route | Meaning |
| --- | --- |
| `GET /jobs` | `{timezone, jobs: [...]}`. Times are unix seconds; each job has `next_run`, `last_run`, `last_status`, `last_run_id` and `running`. |
| `POST /jobs` | Create a job from `name`, `schedule`, `prompt` and optional `timezone`, `effort`, `once`, `enabled`. 201 with the job, or 400 `{error}` saying what to fix. |
| `PATCH /jobs/<id>` | Change any of those fields. |
| `DELETE /jobs/<id>` | Delete the job, its runs, and stop a run in progress. |
| `POST /jobs/<id>/run` | Run now. 202 `{run_id}`, or 409 if it is already running. |
| `POST /jobs/<id>/stop` | Stop the run in progress. |
| `GET /jobs/<id>/runs` | The saved runs, newest first, without their text. |
| `GET /jobs/<id>/runs/<run>` | One run with its `content`, `error` and `outputs`. |

The workspace tools are `schedule_job`, `list_jobs` and `cancel_job` (see `workspace/sidecar/jobs.py`).

Each job has a chat (`chat_id` on the job and on each run) with source `scheduled`. When a run ends, the server adds
the prompt and what came back (the answer, the error or the stop, and the generated files) to the end of that chat and
marks it unread, so runs show in History with a **Scheduled** label. The chat is made on the first run, and again if it
was deleted. Runs from before chats were stored on the server have no chat; the Jobs tab copies one into a new chat.

## Chats

Chats are stored by the `jammy` server in the same SQLite database (`JAMMY_DATA_DIR/jammy.db`, tables `chats`,
`messages` and `attachments`). The page sends and receives a chat in its own shape: `{id, title, created, updated,
source, pinned, messages: [{id, role, content, t, refs?, ...}]}`, times in milliseconds. Fields the server doesn't use
(reasoning, tool timings and details, outputs, follow-ups, `unreadReply`…) are kept as they are.

Every write gives the chat a new revision (`rev`), counted across all chats.

| Route | Meaning |
| --- | --- |
| `GET /api/chats?since=<rev>` | `{rev, ids, chats}`: the newest revision, every chat id, and the full chats written after `since` (all of them for `since=0`). A chat missing from `ids` was deleted. |
| `GET /api/chats/<id>` | One chat with its `rev`. |
| `PUT /api/chats/<id>` | `{"base": <rev or null>, "chat": {...}}` stores the whole chat. `base` is the revision the writer last read, or `null` to create it. 200 `{rev}`; 409 `{error, chat}` if it changed since `base` (the stored copy is returned); 410 if it was deleted; 400 `{error}` for a bad chat. |
| `DELETE /api/chats/<id>` | Delete the chat and its messages. |
| `PUT /api/attachments/<key>` | Save a small attachment (an image as a `data:` URL, or UTF-8 text; up to 6 MiB) under a 32-hex key. 201, 204 if it is already saved, 409 if the key holds something else. |
| `GET /api/attachments/<key>` | The attachment as text. |

Attachments are kept while a message refers to them (`refs[].key`); one nothing refers to is deleted a week after it
was saved, so a draft keeps its files. Large and binary files go to `/api/uploads` as before.

Without `JAMMY_DATA_DIR` these routes answer 503 with an `error` that says so, and the page shows it in a banner.

The page loads every chat when it opens, then asks for the chats changed since its last look every 20 seconds while it
is visible and when it becomes visible again. It writes each chat it changed. When two devices change the same chat at
once, the one with a reply running keeps its copy; otherwise the page takes the server's copy and says so.
