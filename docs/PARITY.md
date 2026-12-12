# Parity plan: jammy-next vs Jammy on Hermes

This is the to-do list for bringing jammy-next up to what the original Jammy did when it ran on Hermes
([aaronburt/jammy](https://github.com/aaronburt/jammy) at `f0d1892`). It is written so that any coding agent, or a
person, can pick up one item and finish it without other context. Read [How to use this file](#how-to-use-this-file)
and [Ground rules](#ground-rules) first, then the item.

"Parity" here means **the things Jammy users relied on still work**, not that every Hermes feature is rebuilt. The
project is deliberately smaller than Hermes; see [Out of scope](#out-of-scope).

## How to use this file

1. Pick the first unticked item in the [checklist](#checklist) whose **Depends on** items are all ticked. Items in
   the same section can usually be done in order; items in different sections are independent unless listed.
2. Read the item's section. **Where** names the files to change, **Reference** points at the old Jammy code that did
   the same job (read it, don't copy Hermes-specific parts), and **Done when** is the acceptance test.
3. Make one pull request per item (small items in the same area can share one). In that PR, tick the item's box in the
   checklist below and update the user-facing docs (`README.md`, `docs/docker.md`) for what changed.
4. If an item needs a decision still in the Open table under [Open decisions](#open-decisions), use the stated
   default and say in the PR that you used it. Decisions already in the Decided table are final.
5. If you find work that isn't listed, add it as a new item at the end of the right section with the next free number,
   in the same format. Don't renumber existing items.

## Ground rules

These come from decisions the owner has already made. Don't reverse them in an item's PR.

- **No Hermes.** Nothing may talk to Hermes, read Hermes sessions or keep Hermes-shaped APIs (`/v1/*` proxying,
  `X-Hermes-Session-Id`, `/api/sessions`). The old repo is reference only.
- **Streamlined, not a clone.** Build the simplest thing that covers how Jammy was used. When in doubt, leave a feature
  out and add a line to [Out of scope](#out-of-scope).
- **Three core containers** (see `docs/docker.md`): `jammy` (Alpine, Rust/Rocket server, the only published port),
  `workspace` (Ubuntu, the Pydantic AI agent sidecar and its shell; reachable only from `jammy` with
  `WORKSPACE_TOKEN`) and `llm` (LiteLLM proxy; the only container with provider keys).
- **Any model endpoint** goes through the LiteLLM proxy. The sidecar only speaks OpenAI-style to `http://llm:4000/v1`.
  Never add provider SDKs or provider keys to the sidecar or the server.
- **Provider errors are shown as they come.** No retries, backoff or special rate-limit handling anywhere (sidecar,
  proxy or server).
- **The workspace container is the safety boundary.** The agent has a real shell with passwordless `sudo` inside it.
  No Docker socket and no host mounts other than the named volumes.
- **Jammy always runs behind its server, launched with Docker Compose.** Don't reintroduce opening `index.html`
  directly or a demo mode.
- **The page has no build step and a strict CSP.** Plain ES modules in `web/assets/js/`, shared mutable values on
  `state` in `web/assets/js/state.js`, no inline scripts or styles, no third-party URLs. Server config reaches the page
  only through the `<script id="jammy-config" type="application/json">` block filled in by `render_page` in
  `server/src/main.rs`.
- **Settings that hold secrets or change the deployment live in `.env`**, never in the page. `jammy` and `llm` read all
  of it (`env_file`); the workspace and firewall get only the variables they need, listed in `docker-compose.yml`,
  never a secret of another container (`workspace/tests/test_settings.py` checks both).
- **Tests stay green**, and new behaviour gets tests:
  - `cd server && cargo test && cargo clippy --all-targets -- -D warnings`
  - `cd workspace && pip install -r requirements.txt && python3 -B -m unittest discover -s tests -t .`
  - Page changes: run `cd server && JAMMY_WEB=../web JAMMY_AUTH=off cargo run` (optionally with `WORKSPACE_URL` pointing at a mock
    sidecar) and check the page in a browser or with Playwright.
- **Pydantic AI moves fast.** Before using an API named in this file, check the installed version
  (`python -c "import pydantic_ai; print(pydantic_ai.__version__)"`) and the guide bundled with it at
  `pydantic_ai/.agents/skills/building-pydantic-ai-agents/SKILL.md` inside the installed package. Names below were
  checked against `pydantic-ai-slim` 2.80.

## Checklist

Size: **S** about a day, **M** a few days, **L** a week or more.

**Already at parity** (shipped in PR #1 and PR #2)

- [x] Streaming replies with reasoning, Stop, Steer and queued follow-up messages
- [x] Live replies kept on the server while the browser is away, with catch-up on return
- [x] Continue on another device, Branch here, drafts, History pins and search, `@` chat mentions
- [x] Text and image attachments, question cards, reply actions (download, save code, quote)
- [x] Home-screen greetings, follow-up suggestions and chat summaries (`POST /api/complete`)
- [x] Saved tasks (prompt and thinking level, kept in the browser)
- [x] Generated files: per-reply output folder, downloads and previews
- [x] Settings → App updates (every container and the checkout's files since P8)
- [x] Ubuntu workspace with a shell tool (sudo, timeouts, bounded output, killed on Stop)
- [x] File-based memory: `remember`, `recall`, `forget`, and an index the agent sees every turn
- [x] Any model endpoint through the LiteLLM proxy; provider errors shown as sent

**Foundations**

- [ ] [P1 Smoke-test the whole stack on real Docker](#p1-smoke-test-the-whole-stack-on-real-docker) · S
- [x] [P2 One event contract between sidecar, server and page](#p2-one-event-contract-between-sidecar-server-and-page) · M
- [x] [P3 Tool output in the tool pill](#p3-tool-output-in-the-tool-pill) · S · after P2
- [x] [P4 Thinking levels set the model's reasoning effort](#p4-thinking-levels-set-the-models-reasoning-effort) · S
- [x] [P5 Model list and connection test in Settings](#p5-model-list-and-connection-test-in-settings) · S
- [x] [P6 OpenCode Go compatibility](#p6-opencode-go-compatibility) · S
- [x] [P34 Sign-in](#p34-sign-in) · S

**Workspace**

- [x] [P7 Keep apt-installed packages when the workspace is recreated](#p7-keep-apt-installed-packages-when-the-workspace-is-recreated) · S
- [x] [P8 App updates update every container](#p8-app-updates-update-every-container) · M · after P7
- [x] [P9 MCP tools](#p9-mcp-tools) · M
- [x] [P31 Background shell commands](#p31-background-shell-commands) · S
- [x] [P32 Optional browser tools](#p32-optional-browser-tools) · S
- [x] [P35 Web search and page reading](#p35-web-search-and-page-reading) · S

**Server-side chats and history**

- [x] [P10 Chats stored by the server (SQLite)](#p10-chats-stored-by-the-server-sqlite) · L
- [x] [P11 The page reads and writes server chats](#p11-the-page-reads-and-writes-server-chats) · M · after P10
- [x] [P12 The server builds each model request](#p12-the-server-builds-each-model-request) · M · after P10
- [ ] [P13 Tool calls stay in context across turns](#p13-tool-calls-stay-in-context-across-turns) · M · after P10
- [ ] [P14 History panel from the server](#p14-history-panel-from-the-server) · S · after P11
- [x] [P15 Generated files are saved with the message](#p15-generated-files-are-saved-with-the-message) · S · after P10

**Approvals and safety**

- [ ] [P16 Safety policy and reviewer in the sidecar](#p16-safety-policy-and-reviewer-in-the-sidecar) · M
- [ ] [P17 Approval cards that pause and resume a reply](#p17-approval-cards-that-pause-and-resume-a-reply) · L · after P2, P16
- [ ] [P18 Auto and Turbo permissions per reply](#p18-auto-and-turbo-permissions-per-reply) · S · after P17
- [x] [P33 Shell command risk classifier](#p33-shell-command-risk-classifier) · M · after P16, P17 (see its note: built with the approval plumbing it needs)
- [x] [P36 Privacy shield](#p36-privacy-shield) · M (new, not in old Jammy)

**Compaction and pinning**

- [x] [P19 Auto-compact in the sidecar](#p19-auto-compact-in-the-sidecar) · M
- [ ] [P20 Pin to context and Model context settings](#p20-pin-to-context-and-model-context-settings) · S · after P19

**Memory**

- [x] [P21 Memory panel](#p21-memory-panel) · S

**Scheduled jobs (cron)**

- [x] [P22 Job storage and scheduler](#p22-job-storage-and-scheduler) · M
- [x] [P23 Jobs panel](#p23-jobs-panel) · S · after P22
- [x] [P24 The agent can create and change jobs](#p24-the-agent-can-create-and-change-jobs) · S · after P22
- [x] [P25 Unattended runs and approvals](#p25-unattended-runs-and-approvals) · S · after P17, P22

**Discord**

- [x] [P26 Discord bot: chat in a channel or thread](#p26-discord-bot-chat-in-a-channel-or-thread) · L · after P10, P12
- [ ] [P27 Discord approvals, files and job pings](#p27-discord-approvals-files-and-job-pings) · M · after P26, P17, P22

**Skills and goals (simplified)**

- [ ] [P28 Skills folder](#p28-skills-folder) · S
- [ ] [P29 Pinned objective instead of goals](#p29-pinned-objective-instead-of-goals) · S

**Finish**

- [ ] [P30 Parity review](#p30-parity-review) · S · after everything above

## Open decisions

### Decided

The owner has settled these. Don't reopen them in an item's PR.

| Question | Decision | Affects |
| --- | --- | --- |
| Does the browser keep an offline copy of server chats? | No. Chats are served and streamed by the server. The browser may cache them only to make the page faster, and the page never depends on that cache (no offline mode). Drafts stay in the browser. | P11 |
| Which shell commands need approval? | None while they run in the workspace container. The container is the boundary, so shell runs without approval. The reviewer and approvals apply to tools that act outside the container (MCP). An optional risk classifier for shell commands (P33, done) can hold risky ones for approval. | P16, P33 |
| What may a Discord chat do without asking? | Less than the page. The memory index is hidden; memory tools, job tools and shell commands touching the memory folder wait for an Approve/Deny card that only trusted Discord ids can answer; the shell risk check is always on. See docs/tool-safety.md#discord. | P26, P27 |

### Open

An item that hits one of these uses the default. When the owner decides, move the row up to Decided and replace
"Default" with "Decision".

| Question | Default | Affects |
| --- | --- | --- |
| Is a pinned objective enough in place of Hermes goals? | Yes, no goal loop. | P29 |
| Model providers besides OpenCode Go? | Whatever LiteLLM supports, configured in `litellm/config.yaml`; nothing provider-specific in code. | P5, P6 |
| Retention for generated files? | Keep until deleted by hand, as today. | P15 |

---

## Foundations

### P1 Smoke-test the whole stack on real Docker

**What:** The images and `docker-compose.yml` from PR #2 were never run together (the PR was built without a Docker
daemon). Run them on a real Docker host and fix whatever breaks before building on top.

**Where:** `Dockerfile`, `workspace/Dockerfile`, `workspace/entrypoint.sh`, `docker-compose.yml`,
`docker-compose.build.yml`, `litellm/config.yaml`, `.env.example`, `docs/docker.md`.

**Steps:** `cp .env.example .env`, fill it in with a real OpenAI-compatible endpoint, then
`docker compose -f docker-compose.yml -f docker-compose.build.yml up -d --build` and open http://localhost:8080.

The stack has been built and tested on Docker Desktop with LiteLLM and a mock OpenAI-compatible endpoint. The
workspace entrypoint now keeps LF line endings in Windows checkouts. P6 verified live replies and shell calls with
OpenCode Go. The full P1 checklist still needs a live-provider run.

**Done when:** each of these works, and the fixes are merged:
- Asking "run `uname -a` and tell me the kernel" shows a 💻 tool line and a correct answer.
- "Remember that my favourite colour is teal", then in a new chat "what's my favourite colour?" answers teal, and
  `docker compose exec workspace cat /memory/index.md` lists the memory.
- "Make a file hello.txt that says hi" shows hello.txt under the reply, and it downloads.
- Stop during "run `sleep 120`" ends the reply, and `docker compose exec workspace ps aux` shows no `sleep`.
- A wrong `LLM_API_KEY` shows the provider's error text in the chat.
- `docker compose restart workspace` keeps memories and files in `/workspace`.
- Optional: a CI job that starts the compose stack with a mock OpenAI server in place of `llm` and runs one reply.

### P2 One event contract between sidecar, server and page

**What:** Today the sidecar streams OpenAI-style chunks plus ad-hoc `event: tool` frames, and the page guesses what is a
tool line (`/tool/i` on the event name, `delta.tool_calls`) in `handleEvent` in `web/assets/js/stream.js`. Replace that
with one documented set of named events that later items (tool output, approvals, jobs, Discord) all use.

**Where:**
- New `docs/events.md`: the contract. Each event is an SSE `event: <name>` line with a JSON `data:` line:
  `text {delta}`, `reasoning {delta}`, `tool.start {id, tool, emoji, label, args}`,
  `tool.end {id, ok, output, truncated}`, `approval {id, tool, label, args, reason}` (used by P17),
  `error {message}`, `done {}`. The server already adds the `files` list to the reply's terminal event; document it.
- `workspace/sidecar/agent.py` `stream_reply`: emit these events (`FunctionToolCallEvent` → `tool.start`,
  `FunctionToolResultEvent` → `tool.end`, using the tool call id).
- `server/src/replies.rs` `run_backend`: still relays blocks whole; detect the end by `event: done` / `event: error`
  instead of `data: [DONE]` and `data: {"error"`.
- `web/assets/js/stream.js` `handleEvent` and `sseReader`: switch on the event name; delete the guessing and the
  `delta.tool_calls` handling. Tool lines are still written into the message as today (`parseContent` in
  `web/assets/js/markdown.js` turns them into pills) so saved chats keep rendering.
- `POST /api/complete` is not streamed and doesn't change.

**Reference:** old Jammy's `handleEvent` in `web/assets/js/stream.js` and the approval frames in
`server/src/replies.rs` (`decide`, `settle`), which this contract extends.

**Done when:** sidecar tests assert the event sequence for a reply with text, reasoning and a tool call; server tests
in `replies.rs` use the new events; a chat saved before the change still opens and renders the same; no code path
mentions `tool_calls` or matches event names with a regex.

### P3 Tool output in the tool pill

**What:** Expanding a tool pill shows only the call's arguments (`m.full[k]`). Hermes showed what the tool returned.
Show the output (and for shell, the exit status) under the arguments.

**Where:** `workspace/sidecar/agent.py` (send `tool.end` with the tool's return text, capped at about 16 KB for the page,
with `truncated: true` when cut; `shell.py` already caps what the model sees); `web/assets/js/stream.js` and the `sink`
in `web/assets/js/reply.js` (store output per tool, e.g. `m.out[k]`, next to `m.full[k]`); the pill rendering in
`web/assets/js/messages.js` (an "Output" `<pre>` below the arguments, plus a failed state when `ok` is false);
`web/assets/js/handoff.js` (carry and sanitise `out` like `full`); `web/assets/jammy.css`.

**Done when:** expanding a shell pill shows the command, its output and exit status; a failing command shows as failed;
the output survives reload and Continue on another device; a 1 MB output doesn't freeze the page.

### P4 Thinking levels set the model's reasoning effort

**What:** Quick / Balanced / Smart only change a line of the prompt (`profile` in `server/src/request.rs`). The server
also sends `reasoning_effort` (low, high, "ultra", from the same function), but the sidecar ignores it. Make the level
set the model's thinking effort as well.

**Where:** `server/src/request.rs` (`profile`: use real values, e.g. quick `low`, deep `medium`, critical `high`;
"ultra" is not a valid value); `workspace/sidecar/server.py` `reply` and `complete` (read `reasoning_effort` from the
body); `workspace/sidecar/agent.py` (pass it as the run's model settings, `ModelSettings(thinking=...)`);
`litellm/config.yaml` (set `litellm_settings: drop_params: true` so models without reasoning support don't reject the
parameter).

**Done when:** a sidecar test shows the outgoing model request carries the effort for each level; a model without
reasoning support still answers at every level; the prompt line per level stays.

**Done:** the sidecar sends `openai_reasoning_effort` rather than `thinking`, because Pydantic AI drops `thinking` for
model names it has no reasoning profile for (most names behind the proxy). The page can also pick an effort that
overrides the level (`effort` on `POST /api/reply`); the risk classifier always runs without one.

### P5 Model list and connection test in Settings

**What:** Settings has a free-text "Model name (optional)" field (`sModel` in `web/index.html`). Old Jammy listed the
backend's models and could test the connection. Offer the proxy's models and a test button.

**Where:** sidecar `GET /models` in `workspace/sidecar/server.py` (calls the proxy's `GET /v1/models`); server
`GET /api/backend/info` in `server/src/workspace.rs` (the default model name and the list); `web/assets/js/settings.js`
and `web/index.html` (a `<datalist>` on the model field, and a "Test connection" button that sends a one-word
`/api/complete` and shows the result or the provider's error).

**Reference:** old Jammy's Settings connection test (`web/assets/js/settings.js`, which called `GET /v1/models`).

**Done when:** the field suggests the models LiteLLM reports; the test shows "OK, model X answered" or the provider's
error; an empty field still means the server default (`MODEL_NAME`).

**Done:** the list is `GET /api/models` and is also offered by the 🎛️ model picker at the end of the level pill. LiteLLM
needs `check_provider_endpoint: true` for a wildcard route to list the endpoint's real models.
Later the Settings field and its test were removed: the 🎛️ picker is the only place to choose a model, the default
is `MODEL_NAME` in `.env`, and a saved name the proxy no longer lists falls back to it.

### P6 OpenCode Go compatibility

**What:** OpenCode Go requires a stable `x-opencode-session` header per conversation and asks third-party clients to
identify themselves with their own user agent.

**Where:** `web/assets/js/stream.js` sends the chat ID; `workspace/sidecar/server.py` derives a stable LiteLLM
session ID from it and generates independent IDs for helper calls. The native Go route in `litellm/config.yaml`
forwards `x-opencode-session` and sets the user agent. [Docker setup](docker.md#choose-the-model-endpoint) has the
verified base URL.

**Done when:** with a Go key, a reply with a tool call works end to end; the provider receives the user agent and a
session header that is the same for every turn of a chat and different between chats; the verified base URL is in
the Docker setup instructions.

### P34 Sign-in

**What:** Old Jammy left sign-in to whatever sat in front of it. jammy-next is reachable on the web and the agent has
`sudo`, so the server signs people in itself: one password, or a trusted header from a sign-in proxy.

**Where:** `server/src/auth.rs` (a request fairing, so routes need no guards), `web/login.html` and
`web/assets/js/login.js`, `web/assets/js/auth.js` (Sign out, and back to sign-in on a 401), `docs/docker.md#sign-in`.

**Done when:** with `JAMMY_PASSWORD` set, the page and every `/api` route refuse a browser that hasn't signed in, the
right password gives a 30-day `HttpOnly` cookie, wrong ones are rate limited, Sign out ends the session and changing
the password ends all of them; `/internal/*` still answers only `WORKSPACE_TOKEN`; with nothing set Jammy stays
locked and says how to set a password.

## Workspace

### P7 Keep apt-installed packages when the workspace is recreated

**What:** `apt` installs live in the container's own filesystem, so they are lost when the container is recreated
(for example after pulling a new workspace image). npm global installs already survive in `/home/agent`; pip installs go to the venv at `/opt/venv`, which does not.

**Where:** `workspace/entrypoint.sh` and `workspace/Dockerfile`; the agent instructions in `WORKSPACE_PROMPT` in
`workspace/sidecar/agent.py`; `docs/docker.md` ("The workspace and memory").

**Approach (recommended):** keep a package list in a volume, `/home/agent/.jammy/apt-packages.txt`. Install a small
`apt` / `apt-get` wrapper earlier in `PATH` (or a `sudo` hook) that appends successfully installed package names to it,
and have the entrypoint run `sudo apt-get update && sudo apt-get install -y $(cat ...)` on start when any listed
package is missing. Tell the agent the file exists so it can remove entries. Keep start-up fast when nothing is missing.

**Done when:** the agent installs `cowsay` with apt; `docker compose up -d --force-recreate workspace`; `cowsay hi`
works again without asking the agent; a package removed from the list is not reinstalled; start-up with an empty list
takes no longer than before.

### P8 App updates update every container

**What:** Settings → App updates pulls and recreates only the `jammy` service (`scripts/jammy-updater.py` checks the
`jammy` service's image). The workspace and the proxy are only updated by hand.

**Where:** `scripts/jammy-updater.py` (handle `jammy`, `workspace` and `llm`; pull all, recreate only services whose
image changed, health-check each, roll each back on failure); `server/src/updates.rs` and `web/assets/js/updates.js`
(show per-service status); `docs/docker.md` ("Update from Settings").

**Notes:** recreating `workspace` kills a running reply, so refuse or warn while replies are running (the server knows,
`server/src/replies.rs`). Recreating it also drops apt installs, which is why this comes after P7. The `llm` image is
pinned in `docker-compose.yml` (`ghcr.io/berriai/litellm:v1.113.0`), so updating it means changing that pin in a
release, not pulling `latest`.

**Done when:** one click on a host with an older workspace image pulls and recreates `workspace` and `jammy`, both come
back healthy, and the page shows what was updated; a broken image rolls back that service; clicking with a reply
running asks first.

**Built:** the updater also fast-forwards the checkout to the images' commit (local edits stop it; they belong in
`.env` and `docker-compose.override.yml`), reuses the Compose files the stack was started with, rolls back files and
images together, and Jammy asks it to update every 15 minutes while nothing runs (`JAMMY_AUTO_UPDATE`). Overlays go in
`COMPOSE_FILE` in `.env`. Tested on real Docker with a local registry; `workspace/tests/test_updater.py` fakes it.

### P9 MCP tools

**What:** Hermes gave the agent MCP tools (old Jammy's safety policy examples are Home Assistant MCP tools). Let the
owner list MCP servers in a config file and expose their tools to the agent.

**Where:** a config file in a volume, e.g. `/home/agent/.jammy/mcp.json` using the common `{"mcpServers": {...}}`
shape (stdio `command`/`args`/`env`, or `url` for streamable HTTP); `workspace/sidecar/agent.py` (load each server as
a Pydantic AI MCP toolset or capability; check the installed version's guide for the current class); tool pills use a
🔌 emoji and the tool name; `docs/docker.md` (how to add a server, where secrets for MCP servers go: an env file in the
volume, never `.env` of the jammy container).

**Done when:** a configured MCP server's tools are called by the agent and shown as pills with output (P3); a server
that fails to start produces one clear tool error and doesn't break replies; tool names are prefixed by server so two
servers can't collide. Once P16 lands, MCP tools go through the safety policy.

**Built as (differs from the plan above):** the owner asked for an MCP tab in the page rather than a config file. The
`jammy` server keeps the list in its SQLite database (`server/src/mcp.rs`, `/api/mcp`), with header and environment
values stored there and never sent back to the page, and adds the enabled servers to every reply and job run as
`mcp_servers` (the page can't add its own). The sidecar (`workspace/sidecar/mcp.py`) connects each one as a Pydantic AI
`MCPToolset` for that reply (streamable HTTP, SSE, or a stdio command run in the workspace without its secrets),
filtered by the per-tool switches and prefixed `mcp_<server>_`; a server that fails to connect is one failed 🔌 card.
`POST /api/mcp/<id>/test` lists a server's tools. Approvals don't wait for P16: each server has a policy (`risky`
follows the P33 risk check with an MCP-specific classifier prompt and a read-only rule, `always` asks every call,
`never` trusts it), using the P33 approval plumbing (`ToolGate` in `approvals.py`). Scheduled jobs wait for an
approval (P25). See [docker.md](docker.md#mcp-servers) and [tool-safety.md](tool-safety.md#mcp-tools). When P16
lands, fold the per-server policy into its policy file or keep it as the page's view of it.

### P31 Background shell commands

**What:** Let long shell commands run as jobs while the current chat continues. Short commands return their results
to the model in the same turn.

**Where:** `workspace/sidecar/shell.py` owns job lifetimes and bounded logs. A successful background launch carries
its ID on `tool.end`. The server proxies status and cancellation and the page shows a card in the originating reply.

**Done when:** a follow-up can finish in the same chat while the job runs, progress and logs survive a browser
reload, and **Cancel job** stops the command. A completion callback writes one model update even if the browser
is closed.

### P32 Optional browser tools

**What:** Provide an optional Camofox browser service with isolated sessions per chat. Jammy exposes navigation,
page reading, link clicks, tab management, and screenshots through the Camofox MCP adapter.

**Where:** `docker-compose.camofox.yml`, `browser/`, and `workspace/sidecar/browser.py`. Screenshots use the existing
generated-file delivery path.

**Done when:** an enabled deployment can open and read a page, follow a link, and attach a valid PNG from the
browser. A separate chat sees a separate set of tabs, and the default deployment runs without the browser.

### P35 Web search and page reading

**What:** Built-in `web_search` and `read_page` tools, so the agent can look things up without the optional browser.
Search goes to a self-hosted SearXNG container (no API keys); `read_page` fetches a public page from the workspace and
keeps its main text as Markdown.

**Where:** `workspace/sidecar/web.py`, `searxng/settings.yml`, the `searxng` service in `docker-compose.yml` (on a
`search` network only the workspace joins), the prompt line in `workspace/sidecar/agent.py`, and `PAGE_TOOLS` in
`web/assets/js/messages.js` for the "Pages visited" cards.

**Done when:** a chat, a scheduled job and a Discord reply can each search and read a page; `read_page` refuses
private hosts and addresses (also after a redirect); a deployment without `SEARXNG_URL` has `read_page` but no
`web_search`.

### P36 Privacy shield

**What:** New, at the owner's request: private details are swapped for placeholders such as `{{HOME_ADDRESS}}` before
anything reaches the model provider and swapped back locally. Known details come from a list the user teaches;
details found in a new message (rules, plus OpenAI's Privacy Filter running locally) wait for the user's hide or allow.
The owner allowed the detector, a token classifier rather than a chat model, as the one exception to "every model call
goes through LiteLLM".

**Where:** `workspace/sidecar/privacy.py` (the swap on the HTTP connection to the proxy, screening, cards),
`privacy/` (the detector image), `docker-compose.privacy.yml`, `server/src/privacy.rs` (the list, `/api/privacy`),
`web/assets/js/privacy.js` and the privacy card in `approvals.js`. See `docs/privacy-shield.md`.

**Done when:** with `PRIVACY_SHIELD=on`, a taught detail never appears in a request to the proxy, the reply and tool
calls get the real value, a new email address in a message waits for Hide it or Send as is and the answer is
remembered, and with the shield off requests are unchanged.

## Server-side chats and history

### P10 Chats stored by the server (SQLite)

**What:** Chats live in each browser's IndexedDB (database `jammy-attachments`, store `state`; see
`web/assets/js/storage.js`). Scheduled jobs and Discord create and continue chats with no browser open, so the server
must own them. Old Jammy relied on Hermes's session store for this.

**Where:**
- `server/Cargo.toml`: add `rusqlite` with the `bundled` feature (the runtime image is Alpine).
- New `server/src/store.rs`: open `JAMMY_DATA_DIR/jammy.db` (default `/data`), run migrations on start. Tables:
  `chats (id, title, created, updated, source, pinned, settings_json, objective_json)`, `messages (id, chat_id, seq,
  role, content, refs_json, meta_json, created)` where `meta_json` holds what the page stores per message today
  (reasoning, tool timings `tt`, tool details `full`, `out`, files, stopped, steered, pinned), and
  `attachments (id, chat_id, mime, name, bytes)`.
- New routes in `server/src/main.rs`: `GET/POST /api/chats`, `GET/PATCH/DELETE /api/chats/<id>`,
  `GET/POST /api/chats/<id>/messages`, `GET /api/attachments/<id>`.
- When a reply finishes, the server writes the assistant message itself (today only the browser does), so a reply that
  completes with no browser open is not lost. `server/src/replies.rs` knows the reply's chat and message ids once the
  page sends them in the start request.
- `docker-compose.yml`: a `data:/data` volume for `jammy`; `docs/docker.md`: backup note.

**Done when:** Rust tests cover create, list, append, edit, delete and the finished-reply write; a reply started, then
left with the browser closed, is in the database when it ends; the database survives `docker compose up -d`.

**Built** (with P11 and P15): `server/src/chats.rs` and a migration in `store.rs`. The API is simpler than sketched
above: the page writes a whole chat with `PUT /api/chats/<id>` and the revision it last read, the server refuses a
stale write with the stored copy (409), and `GET /api/chats?since=<rev>` returns what changed; see
[events.md](events.md#chats). Unknown chat and message fields go in a `meta` JSON column instead of fixed
`settings_json`/`objective_json` columns. Attachments are keyed by the page's ref key with no `chat_id`; one no message
refers to is swept after a week. A finished reply is written by the server only if the page hasn't saved it 15 seconds
after it ends (`replies.rs` rebuilds the message from the replay log the way the page does). The `data` volume already
existed for jobs; surviving `docker compose up -d` was not tried in Docker here.

### P11 The page reads and writes server chats

**What:** Switch the page from IndexedDB to the P10 API, and move existing chats across once.

**Where:** `web/assets/js/storage.js`, `chats.js`, `history.js`, `drafts.js`, `state.js`, `handoff.js`.

**Notes:** On first load after the change, upload every chat and attachment in IndexedDB to the server, then mark the
browser as migrated (don't delete the IndexedDB copy in the same release). Drafts may stay in the browser. Continue on
another device becomes much simpler: the chat is already on the server, so the link only has to open it and attach to
any live reply; keep the one-time link, drop the chat copy in `server/src/handoff.rs`. Branch here creates a server chat.
The browser keeps no offline copy of chats (see [Decided](#decided)): the server serves and streams them, and any
browser-side cache exists only for speed and is never the source of truth. The IndexedDB copy kept for migration is
removed in a later release.

**Done when:** a chat started on one device appears in History on another without a handoff link; existing chats
appear after the first load with their attachments; deleting a chat deletes it on the server; if the server's store is
unavailable the page shows a clear banner instead of serving chats from a local copy.

**Built:** `web/assets/js/sync.js` loads chats, writes changed ones, and asks for changes every 20 seconds while the
page is visible. The owner asked for the IndexedDB copy to be cleared after the move, so it is, but only once every
chat is confirmed on the server; a failed move keeps it and tries again next load. Pins moved from `localStorage` to
the chat (`pinned`). Small attachments go to `/api/attachments` instead of IndexedDB. The handoff link now carries only
the chat id. Two devices writing one chat at once: a running reply keeps its copy, otherwise the server's copy wins
and the page says so.

### P12 The server builds each model request

**What:** The page builds the model request (persona and settings prompt, thinking level line, attachments as parts,
`@` chat transcripts, queued and steered messages) in `web/assets/js/reply.js`. Jobs and Discord have no page, so the
server must build the request from a stored chat.

**Where:** move the request building from `web/assets/js/reply.js` (`buildMessages`, called from `run`) and the
prompts in `web/assets/js/config.js` into a new `server/src/request.rs`. The page then sends only
`{chat_id, message_id, level, model?}` to `/api/reply`. `outputs.rs` `prepare` (the file-delivery note) runs on the
built request as today. Persona settings (name, persona on/off, custom prompt from Settings) move into the chat or a
server-side settings record.

**Done when:** a Rust test builds the same request as today's page for a chat with an attachment, an `@` transcript
and a steered message; the page no longer sends message history; replies from the page behave as before.

**Notes (done):** `server/src/request.rs` has `build` (page and Discord replies) and `for_job` (scheduled runs). The
test fixture `server/src/request/fixture.json` and `expected.json` (the old `buildMessages` output for it) pin the
format. The persona is a server setting (`/api/persona`, settings key `persona`); a browser with a custom persona
sends it up once. A scheduled run now carries the last 40 messages (20 runs) of its job's chat as history, so it
can compare with earlier runs; compaction (P19) shortens that if it grows.

### P13 Tool calls stay in context across turns

**What:** `parse_request` in `workspace/sidecar/agent.py` rebuilds history from text only, so on the next turn the model
no longer sees which commands it ran or what they returned. Hermes kept them in its session. Keep the agent's own
message history per chat.

**Where:** at the end of a run, the sidecar returns the run's new messages serialised with Pydantic AI's
`ModelMessagesTypeAdapter` (in the `done` event or a separate call); the server stores them with the assistant message
(P10, e.g. a `model_messages` column); P12 sends them back as history on the next turn; the sidecar uses them instead
of rebuilding from text when present. Large tool outputs in stored history are cut so a chat can't grow without
bound; compaction (P19) handles the rest.

**Done when:** "run `ls /etc | head -3`", then "what was the second file?" is answered without re-running the command;
a chat saved before this change still continues (falls back to text history).

### P14 History panel from the server

**What:** History lists chats from the server, with the badges old Jammy had: running, needs approval (P17), new
(finished while you were away), and where the chat came from (Jammy, Scheduled, Discord).

**Where:** `web/assets/js/history.js`, `render.js`, `web/index.html`, `jammy.css`; a `source` field on chats (P10);
search on the server (`GET /api/chats?q=`, SQLite FTS5 or `LIKE` is fine at this size).

**Reference:** old Jammy `web/assets/js/history.js` (the source labels in `SRC` in `hermes.js`, the running and
approval badges).

**Done when:** a chat created by a job or Discord shows its source label; a reply finishing while the tab is hidden
shows "new"; search finds text in messages that aren't loaded in the page.

**Partly built** with P10: History shows the **Scheduled** and **Discord** source labels, and a reply finished while
the tab was hidden (or by a job) shows "New reply" on every device. Left: search on the server (the page still searches
the chats it has loaded, which today is all of them).

### P15 Generated files are saved with the message

**What:** The list of files a reply produced arrives in the reply's terminal event and is stored only in the browser.
Store it with the message on the server so the files show in every browser and in Discord.

**Where:** `server/src/replies.rs` (where `terminal["outputs"]` is set) writes the manifest into the message's
`meta_json` (P10); `web/assets/js/outputs.js` reads it from the message.

**Done when:** a reply's files show after reload, on another device, and for replies that finished with no browser
open; downloads keep the existing size and type limits in `server/src/outputs.rs`.

**Built** with P10: the page saves `outputs` with the message as before, which now lands on the server, and the
server's own finished-reply write takes the manifest from the reply's last event.

## Approvals and safety

### P16 Safety policy and reviewer in the sidecar

**What:** Old Jammy's `jammy-safety` Hermes plugin checked each tool call against a JSON policy and a reviewer model.
Its policy logic has no Hermes imports. Move it into the sidecar with a policy suited to the workspace: the container
is the boundary, so shell runs without approval (a decision, see [Decided](#decided)), and tools that act outside the
container are checked.

**Where:** new `workspace/sidecar/safety.py`; policy file `/home/agent/.jammy/safety.json` (path overridable with
`JAMMY_SAFETY_POLICY`); `workspace/sidecar/agent.py` (consult the gate before each tool call); tests in
`workspace/tests/test_safety.py` ported from the old `hermes/tests/test_safety.py`.

**Policy shape:** `{"read_tools": [...], "review_actions": {tool: [exact args, ...]}}`.
Built-in tools (`shell`, `remember`, `recall`, `forget`) are always allowed; there is no per-command shell approval
(P33 adds a risk classifier later). MCP tools in
`read_tools` run after the reviewer clears them; tools in `review_actions` with matching arguments need approval;
anything else is blocked with a message the model can read. The reviewer is one tool-less call through the same proxy
(optional `SAFETY_MODEL_NAME`, default `MODEL_NAME`) using the old `REVIEW_INSTRUCTIONS`, answering ALLOW, BLOCK or ASK;
reviewer errors and ASK become "needs approval". Redact obvious secrets (keys, tokens) from what the reviewer sees.

**Reference:** old Jammy `hermes/jammy-safety/__init__.py` (`load_policy`, `Gate`, `REVIEW_INSTRUCTIONS`) and
`docs/tool-safety.md`. Drop everything that reads Hermes internals (`check_internals`, `approval_check`).

**Done when:** ported tests pass; an empty policy still lets shell and memory work, and no shell command ever produces
an approval request; an unknown MCP tool is blocked with
a clear message; until P17 lands, "needs approval" is treated as blocked.

### P17 Approval cards that pause and resume a reply

**What:** When the gate says "needs approval", the reply pauses and the page shows a card with Approve once / Deny, as
old Jammy did. The decision resumes the same run.

**Where:**
- Sidecar: raise Pydantic AI's `ApprovalRequired` from the gate (or mark tools `requires_approval`), which ends the run
  with `DeferredToolRequests`; keep the run's messages in memory keyed by reply id; emit `approval {id, tool, label,
  args, reason}` (P2); `POST /approval {reply, id, choice}` resumes with `DeferredToolResults` (approved, or denied
  with a message) and continues streaming on the same connection. Unanswered approvals expire after 10 minutes and are
  denied.
- Server: restore `POST /api/reply/approval` in `server/src/replies.rs` (old `decide`, `settle` and the pending map),
  forwarding to the sidecar instead of Hermes; keep pending approvals in the reply log so a reload or handoff shows
  the card again.
- Page: restore `web/assets/js/approvals.js` and its CSS from old Jammy, wired to the P2 events; History shows "needs
  approval" (P14).

**Reference:** old Jammy `server/src/replies.rs` (`decide`, approval frames), `web/assets/js/approvals.js`,
`docs/tool-safety.md` (behaviour), and Pydantic AI's deferred tools docs.

**Note:** P9 already pauses MCP calls on the P33 card (per-server `always`, or `risky` with the risk check on), so
what is left here is the P16 policy file, approvals that survive a sidecar restart, the History badge from the server
and Continue on another device carrying the card.

**Done when:** with an MCP tool in `review_actions`, the reply pauses on a card; Approve runs the call and the reply
continues; Deny makes the agent carry on without it; the card survives reload and Continue on another device; a second
click or an expired card gets a clear message; Stop while paused ends the reply.

### P18 Auto and Turbo permissions per reply

**What:** Old Jammy had a permissions selector in the composer: **Auto** (policy, reviewer and approvals) and **Turbo**
(skip Jammy's checks for this reply). Bring it back as a per-reply flag the server controls.

**Where:** `web/index.html` and `web/assets/js/composer.js` (restore the `permissionsMode` select and note from old
Jammy, shown only when safety is configured); the start request carries `permissions: "auto" | "turbo"`; the server
passes it to the sidecar; the sidecar skips the gate on Turbo. Reload resets to Auto; a running reply keeps the mode it
started with.

**Done when:** a Turbo reply runs a `review_actions` tool without a card, the next reply in Auto asks again, and jobs
and Discord always run as Auto (P25).

### P33 Shell command risk classifier

**What:** Shell runs without approval today (a decision, see [Decided](#decided)). Add a classifier that rates each
shell command's risk before it runs, so risky commands can be held for approval while ordinary work stays frictionless.
It is optional and off by default: with it off, behaviour is exactly as P16 leaves it.

**Where:**
- New `workspace/sidecar/risk.py`: `classify(command, cwd) -> {"level": "low" | "medium" | "high", "reason": str}`.
  Start with fast local rules (recursive deletes outside `/workspace` and `/home/agent`, writes to system paths,
  `curl | sh`, disk and network-config tools, fork bombs), then optionally one tool-less model call through the proxy
  (reuse the P16 reviewer plumbing and `SAFETY_MODEL_NAME`) for commands the rules can't rate. Redact secrets from what
  the model sees. A classifier error rates the command `medium`, never `low`.
- `workspace/sidecar/agent.py` and `shell.py`: call it before running a command when enabled; `low` runs, `medium` and
  `high` follow the policy.
- Policy file (P16): add `"shell_risk": {"enabled": false, "ask_at": "high" | "medium"}`. Commands at or above
  `ask_at` raise the approval request from P17 (card with the command and the reason); below it they run.
- Show the level in the tool pill (P3) and the approval card; Turbo (P18) skips the classifier; jobs and Discord
  follow P25.
- `docs/tool-safety.md` (or `docs/docker.md`): what it rates, how to turn it on, that it is advice on top of the
  container boundary and not a replacement for it.

**Done when:** `workspace/tests/test_risk.py` covers rule hits, the model path with a mocked proxy, and the
error-means-medium rule; with the classifier on and `ask_at` `high`, `rm -rf /` pauses on an approval card while `ls`
and `pip install` run untouched; with it off, no classifier call is made and no shell command ever asks.

**Built as (differs from the plan above):** P16 and P17 weren't done yet, so this item carries the approval plumbing it
needs, for shell only: the sidecar's shell tool emits `approval` and waits on a future that `POST /approval` resolves
(`workspace/sidecar/approvals.py`), the server forwards `POST /api/reply/approval`, and the page shows the card
(`web/assets/js/approvals.js`). This is simpler than Pydantic AI's deferred tools: the run stays alive and the stream
stays open while it waits, so nothing has to be stored or resumed. P17 should reuse it for MCP tools and add what is
still missing there: approvals that survive the sidecar restarting (none do today), the History badge for chats opened
on another device, and Continue on another device carrying the card. Settings are env vars (`SHELL_RISK`,
`RISK_MODEL_NAME`) plus an Auto/Approval/Off choice in the page (Auto blocks risky calls by itself with a safer suggestion, Approval asks; the classifier sees the user's own recent messages as the remit) kept by the server (`/api/safety`), rather than the P16 policy file, which doesn't exist yet; fold them into it when P16 lands. A
classifier failure holds the command for approval whatever `ask_at` is (stricter than "rate it medium"). Each shell call's rating shows on its tool card and tool group. Not done: Turbo (P18). Scheduled jobs (P22) call the same `/reply` with `job: true`
and wait for approval like any reply ([P25](#p25-unattended-runs-and-approvals)). See [tool-safety.md](tool-safety.md).

## Compaction and pinning

### P19 Auto-compact in the sidecar

**What:** Old Jammy's `jammy-progressive` context engine kept recent messages in full and gave older ones
progressively shorter excerpts once the request reached 60% of the model's context window, with no extra model calls.
Its `policy.py` is pure Python.

**Where:** copy `hermes/jammy-progressive/policy.py` from old Jammy into `workspace/sidecar/compaction.py`; apply it
to the message history before each model request with a Pydantic AI history-processing capability (`ProcessHistory`
or a `process_history` hook in v2; `history_processors=` was removed); per-request settings
`{enabled, keep_recent (4 to 60, default 20)}` arrive in the reply request; the context window comes from
`CONTEXT_WINDOW` in `.env` or LiteLLM's model info, default 128k; port `hermes/tests/test_progressive.py`.

**Reference:** old Jammy `hermes/jammy-progressive/`, `docs/auto-compact.md`.

**Done when:** ported tests pass; a long chat over the threshold sends a shorter request (log or test shows it) while
the full chat stays in Jammy; tool call/return pairs are never split; disabled means no change to the request.

### P20 Pin to context and Model context settings

**What:** Restore **Pin to context** on messages (up to five, 4,000 characters each, kept verbatim through compaction)
and Settings → Model context (Auto-compact on/off, keep N recent messages), per chat with a default from New chat.

**Where:** `web/assets/js/messages.js` (old pin button code), `state.js` (`compactOptions`), `settings.js`,
`web/index.html` (old `sCompact` and `sCompactKeep` fields); pins and settings go with the chat (P10) and with Branch
here; `compaction.py` treats pinned messages as kept.

**Reference:** old Jammy `web/assets/js/messages.js` (pin limit, labels), `web/index.html` lines around `sCompact`.

**Done when:** a pinned early message is still verbatim in a compacted request; the sixth pin is refused with the old
message; settings per chat survive reload and appear on another device.

## Memory

### P21 Memory panel

**What:** Memory works but is only visible with `docker compose exec`. Add a panel to read, edit and delete memories.
The agent's saves already show as 🧠 tool lines.

**Where:** sidecar `GET /memory`, `GET/PUT/DELETE /memory/<name>` in `workspace/sidecar/server.py` using
`workspace/sidecar/memory.py`; server proxies at `/api/memory` (`server/src/workspace.rs`); a Memory dialog in the page
(like Saved tasks in `web/assets/js/tools.js`).

**Done when:** the panel lists memories with descriptions, edits one and the agent sees the change on the next turn,
deletes one and the index updates; names and sizes follow the limits in `memory.py`.

**Done:** built as the Memory tab, together with auto-saved memories from quiet chats (`server/src/memory.rs`,
`workspace/sidecar/digest.py`) and relevant memories opened in each reply's prompt; see docs/docker.md#memory.

## Scheduled jobs (cron)

### P22 Job storage and scheduler

**What:** Hermes ran scheduled automations; Jammy needs its own. Jobs are stored by the server and run as normal
replies with no browser attached.

**Built** (PR for P22-P24, before P10 and P12): the server keeps jobs and their last 20 runs in SQLite
(`server/src/store.rs`, tables `jobs` and `runs`, `JAMMY_DATA_DIR`, a `data` volume), and `server/src/jobs.rs` runs a
tick loop every 10 seconds (`croner`, zones with `chrono-tz`, `JAMMY_TIMEZONE` / `TZ`). A run sends the job's prompt
(plus a note that nobody can answer) to the sidecar's `/reply` and keeps the text, tool lines, files and any error.
API: `GET/POST /api/jobs`, `PATCH/DELETE /api/jobs/<id>`, `POST /api/jobs/<id>/run`, `/stop`, `GET /api/jobs/<id>/runs`
and `/runs/<run>`; see [events.md](events.md#scheduled-jobs). Because chats are still in the browser (P10), a run is
**not** yet a chat on the server: the Jobs panel's **Open result** copies it into the browser as a chat.

**Follow-up done with P10:** each job has a chat (`jobs.chat_id`, and `runs.chat_id`) with source `scheduled`; a run
appends its prompt and reply to it and marks it unread, the panel's button is **Open chat**, and History shows a
**Scheduled** label. Still open with P12: building a run's request in `request.rs` (a run still sends only its prompt,
not the chat so far).

**Done when:** tests cover next-run calculation across DST, a missed run while the server was down runs once on
start (not once per missed slot), and two runs of the same job never overlap; a job's result is a normal chat in
History *(met by Open result for now; fully met after the follow-up above)*.

### P23 Jobs panel

**What:** Create, edit, pause, delete and "run now", with next run and last result.

**Where:** a Scheduled jobs tab in the page (a dock button that swaps the chat for `#jobsView`, `web/assets/js/jobs.js`), plus "Schedule…" on a saved
task to prefill a job.

**Done when:** a job can be created and paused from the page, "run now" opens the resulting chat, and the last result
links to its chat.

### P24 The agent can create and change jobs

**What:** "Remind me every weekday at 9 to check the backups" should create a job.

**Where:** sidecar tools `schedule_job`, `list_jobs`, `cancel_job` in `workspace/sidecar/agent.py`. Recommended
transport: the tools emit a `job.request` event (P2) and the server, which relays the stream, applies it and returns
the result through a `POST /tool-result` to the sidecar; or give the sidecar a token-protected internal route on the
server (`http://jammy:8080/internal/jobs`, `WORKSPACE_TOKEN`). Pick one and document it in `docs/events.md`.

**Built:** the second transport. The tools in `workspace/sidecar/jobs.py` call `JAMMY_URL/internal/jobs` with
`WORKSPACE_TOKEN`; a request with `"job": true` gets no job tools. See [events.md](events.md#scheduled-jobs).

**Done when:** the example request creates a job visible in the Jobs panel with the right schedule and timezone; the
agent can list and cancel jobs; a job can't create jobs.

### P25 Unattended runs and approvals

**What:** Nobody is there to answer an approval card during a job or a Discord message from an unlisted context.

**Where:** `server/src/jobs.rs` and the sidecar gate (P16). Jobs always run as Auto. A call that needs approval
pauses the job's reply as usual; the chat shows "needs approval" in History (and pings Discord after P27); if nobody
answers within the approval timeout, it is denied and the agent carries on.

**Done when:** a job that hits a `review_actions` tool waits for approval, can be approved later from History, and is
denied cleanly after the timeout.

**Built as:** P16 and P17 aren't built, so "needs approval" means what the P33 risk check and the per-server MCP policy
(P9) hold, using the P33 approval plumbing. Each job run is now a live reply (`replies::launch`, as Discord's are)
whose message, with the run's id as both message and reply id, sits in the job's chat; the page follows it from History
and answers its card there, so "approve later from History" is the ordinary card. The sidecar's `unattended` gates ask
instead of refusing, with a 12-hour timeout (`UNATTENDED_SECONDS`) instead of 10 minutes, and the `approval` event
carries `unattended` and `expires` for the card. The reply's one-hour limit doesn't count time spent waiting. The Jobs
tab shows `waiting` from the server's job list. Jobs don't run as Auto (Auto is P18); Discord pings for a waiting job
are P27.

## Discord

### P26 Discord bot: chat in a channel or thread

**What:** The owner's only use of Hermes outside Jammy was Discord. A bot in the `jammy` container replaces it.

**Where:** new `server/src/discord.rs` using a Rust Discord library (e.g. `serenity` with the gateway feature), started
from `main.rs` when `DISCORD_TOKEN` is set. `.env`: `DISCORD_TOKEN`, `DISCORD_ALLOWED_USERS` (comma-separated user
ids; required, since the bot drives a shell), optional `DISCORD_CHANNELS`. A table `discord_links (channel_or_thread_id,
chat_id)`. Each channel or thread is one Jammy chat (source "Discord"); a message from an allowed user appends to it
and starts a reply (P12); the reply streams by editing the bot's message at most about once a second and splits at
Discord's 2,000-character limit; tool lines appear as short status lines. Messages from other users are ignored.
Document bot setup (intents: message content) in `docs/docker.md`.

**Done when:** a message in an allowed channel gets a streamed reply; the same conversation shows in Jammy's History
and can be continued from the page; a long reply is split cleanly; a user not on the list gets no reply; the bot
reconnects after a network drop.

### P27 Discord approvals, files and job pings

**What:** The rest of the Discord bridge.

**Where:** `server/src/discord.rs`. Approval events (P17) become a message with Approve once / Deny buttons that call
the same decision path as `/api/reply/approval`, usable only by allowed users. Generated files (P15) are posted as
attachments within Discord's upload size limit, with a link to Jammy for larger ones (only if Jammy has a public URL,
`JAMMY_PUBLIC_URL`). A job can be set to ping a channel with its result (`discord_channel` on the job, P22/P23).

**Done when:** an approval can be answered from Discord and the page updates; a generated image arrives as an
attachment; a job posts its result to the chosen channel.

**Progress:** approval cards (with trusted approvers, `DISCORD_APPROVERS`) and file attachments were built with P26.
Left: job pings (`discord_channel` on a job).

## Skills and goals (simplified)

### P28 Skills folder

**What:** Old Jammy listed Hermes skills in the `@` menu and saved tasks could name one. Replace with a plain folder of
skills in the shared `SKILL.md` format (front matter `name` and `description`, then instructions).

**Where:** `/home/agent/skills/<name>/SKILL.md` (in the `home` volume); `workspace/sidecar/agent.py` lists names and
descriptions in the instructions (like the memory index) and adds a `load_skill(name)` tool returning the body (the
agent can also write skills with the shell); sidecar `GET /skills` and server `GET /api/skills`;
`web/assets/js/mentions.js` lists skills in the `@` menu again (attaching adds "Use the skill X"); saved tasks can name
a skill.

**Reference:** old Jammy `web/assets/js/mentions.js` (skills in the `@` menu), `web/assets/js/tools.js` (saved task
skill).

**Done when:** a skill dropped in the folder shows in `@` and is used when attached; the agent can create a new skill
on request and it appears without a restart; a malformed `SKILL.md` is skipped with a log line.

### P29 Pinned objective instead of goals

**What:** Old Jammy showed native Hermes goals (status and objective) and `@goal`. Replace with one optional
objective per chat: text and a status (active, done, paused), shown in the chat header and sent with every turn. No
goal loop.

**Where:** `objective_json` on the chat (P10; before P10, in the browser's chat object); `server/src/request.rs` (P12)
adds "Current objective: …" to the instructions while active; a sidecar tool `update_objective(status, note)` so the
agent can mark it done; a small header control in the page to set, edit or clear it.

**Reference:** old Jammy Goals panel (`goalsBtn` in `web/index.html`), `server/src/goals.rs` (what to drop).

**Done when:** setting an objective changes the agent's instructions on the next turn; the agent can mark it done and
the header updates; a cleared objective leaves no trace in the request.

## Finish

### P30 Parity review

**What:** Walk through old Jammy's README feature list and `docs/` and confirm each item works in jammy-next, is
covered here, or is listed under [Out of scope](#out-of-scope).

**Done when:** every bullet in old Jammy's README is accounted for in a short table added to this file, and the
README of jammy-next no longer says "first backend milestone".

## Out of scope

Dropped on purpose. Add one only with the owner's agreement.

- Subagents and `delegate_task`, voice, named profiles, Honcho-style user modelling, trajectory export.
- Terminal backends other than the workspace container (Modal, Daytona, SSH, Vercel Sandbox).
- Messaging gateways other than Discord (Telegram, Slack, WhatsApp, ...).
- Importing or listing Hermes sessions, and the Hermes source labels for them.
- Native goal loops (replaced by P29) and a full skills system with a marketplace (replaced by P28).
- Retry, backoff or rate-limit handling for model providers.
