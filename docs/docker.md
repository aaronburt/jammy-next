# Jammy in Docker

Five containers by default. Only `jammy` publishes a port.

```
browser ──► jammy :8080 ──► /              the page
   (Alpine, Rust server)├─► /api/reply     live replies (kept while the browser is away)
                        ├─► /api/complete  one-shot helper calls (greetings, follow-ups, summaries)
                        ├─► /api/chats     chats and their small attachments (SQLite in the data volume)
                        ├─► /api/handoff   continue a chat on another device
                        ├─► /api/outputs   generated files
                        ├─► /api/jobs      scheduled jobs (the scheduler runs in this container)
                        └─► workspace :9000   (internal only, shared token)
                               Ubuntu box with sudo: the Pydantic AI agent, its shell, and its memory,
                               inside the firewall container's network (public internet yes, host and LAN no)
                               ├─► llm :4000   (internal only, workspace key) LiteLLM proxy ──► your model provider
                               └─► searxng :8080  (internal only) web search ──► search engines
```

- **jammy** serves the page and relays each reply from the workspace to the browser. It has no provider keys.
- **workspace** is long-lived. The agent runs bash there as `agent`, who has passwordless `sudo`, so it can install
  anything it needs. There is no Docker socket and no host folder in it, only named volumes. It holds its own proxy
  key (`LITELLM_WORKSPACE_KEY`), which can only list and call models, not your provider key or the proxy's master key.
  See [What the workspace can reach](#what-the-workspace-can-reach).
- **firewall** owns the workspace's network. The workspace joins it (`network_mode: service:firewall`), and only this
  container may change its rules, which keep the workspace off the Docker host and your LAN. See
  [Workspace firewall](#workspace-firewall).
- **llm** is a [LiteLLM](https://docs.litellm.ai/) proxy. It holds the provider key and forwards the workspace's
  OpenAI-style calls to the provider, which is what lets the model endpoint be anything. Only the workspace can
  reach it.
- **searxng** is a self-hosted [SearXNG](https://docs.searxng.org/) metasearch engine behind the agent's `web_search`
  tool. Only the workspace can reach it. See [Web search](#web-search).

Jammy and the workspace share the [reply event format](events.md). Update or rebuild both containers together when
upgrading from a version that used OpenAI-style reply chunks.

## Folder layout

```
jammy-next/
├── web/                      the page (the image copies it in at build time)
│   ├── index.html
│   └── assets/               jammy.css, js/ (ES modules, no build step), vendor/, fonts/
├── server/                   the Rocket server (Cargo.toml, Cargo.lock, src/)
├── workspace/                the workspace image: Dockerfile, the agent sidecar (sidecar/) and its tests
├── browser/                  the optional Camofox browser image
├── privacy/                  the optional privacy detector image (OpenAI Privacy Filter, see privacy-shield.md)
├── litellm/                  the LLM proxy's routes (config.yaml) and who may call it (workspace_auth.py)
├── firewall/policy.conf      what the workspace may reach on the host and LAN (read only by the firewall container)
├── searxng/settings.yml      the web search container's settings
├── scripts/jammy-updater.py  the host-side updater (automatic updates and Settings -> App updates), and its systemd unit
├── Dockerfile                multi-stage: Rust build -> alpine runtime
├── docker-compose.yml        runs the published images
├── docker-compose.build.yml  builds the images from source instead
├── docker-compose.camofox.yml, docker-compose.camofox.build.yml   add the browser tools (published, built)
├── docker-compose.privacy.yml, docker-compose.privacy.build.yml   add the privacy shield's local detector (published, built)
├── .env.example
├── docs/                     docker.md (this file), events.md, tool-safety.md, PARITY.md
└── .github/                  workflows/docker.yml (tests, builds, publishes) and dependabot.yml
```

## Run it

```sh
cd jammy-next
cp .env.example .env        # then fill in .env: the model endpoint and three secrets
docker compose up -d
```

This pulls `ghcr.io/aaronburt/jammy-next:latest`, `ghcr.io/aaronburt/jammy-next-workspace:latest` and the LiteLLM
image. To build from source instead:

```sh
docker compose -f docker-compose.yml -f docker-compose.build.yml up -d --build
```

To update by hand: `git pull && docker compose pull && docker compose up -d`. To have Jammy update itself, see [Updates](#updates).

Open http://localhost:8080. It asks for a password: set `JAMMY_PASSWORD` in `.env` first (see [Sign-in](#sign-in)).

Settings come from `.env`, never the page. After editing `.env`, run
`docker compose up -d` to apply it. `.env` is the only place to set them: `jammy` and `llm` load all of it
(`env_file`), and the `workspace` and `firewall` get a short list in `docker-compose.yml` (the settings the sidecar
reads, its own proxy key and `WORKSPACE_TOKEN`), because the agent's `sudo` shell can read anything its container is
given. `workspace/tests/test_settings.py` fails if a setting reaches no container or a secret reaches the workspace. Required: `WORKSPACE_TOKEN`, `LITELLM_MASTER_KEY` and `LITELLM_WORKSPACE_KEY` (both start with `sk-`),
`LLM_API_BASE`, `LLM_API_KEY` and `MODEL_NAME`, plus one way to [sign in](#sign-in) (`JAMMY_PASSWORD` for most). Optional: `JAMMY_TIMEZONE` (for example `Europe/London`, default
UTC), the zone the agent reports for the current time and scheduled jobs use; `SHELL_RISK` and `RISK_MODEL_NAME`
([shell risk classifier](tool-safety.md)); `JAMMY_UPLOAD_LIMIT_MIB` and `JAMMY_UPLOAD_KEEP_DAYS` (see [Attached files](#attached-files)); and
`CAMOFOX_ACCESS_KEY` for the [browser tools](#browser-tools); `WORKSPACE_FIREWALL=off` to let the workspace reach
the host and LAN ([Workspace firewall](#workspace-firewall)). See `.env.example`.

After changing anything in `web/`, rebuild with the two-file command above. To
work on the page without rebuilding, run the server from `server/` with
`JAMMY_WEB=../web JAMMY_AUTH=off cargo run` and reload the browser after each change. Without
`WORKSPACE_URL` that server has no backend, so replies end with an error saying so.

### Updates

Jammy can keep itself up to date. A small updater (`scripts/jammy-updater.py`, Python 3 and nothing else) runs on the
Docker host in the checkout you run Compose from. Each update:

1. pulls the `jammy` image and reads the commit it was built from;
2. moves this checkout to that commit with a fast-forward, so `docker-compose.yml`, `litellm/config.yaml`, the
   firewall policy and the rest always match the images (a checkout that isn't a git clone keeps its files);
3. pulls every service's image and recreates what changed, using the same Compose files the running stack was started
   with, so an overlay such as the privacy detector is never dropped, and waits up to 5 minutes for them to be healthy;
4. if one doesn't come up, puts back the previous commit and images and starts those again.

Local edits to files git tracks stop it before anything changes, with a message that names them: keep your changes in
`.env` and `docker-compose.override.yml` instead ([Local changes](#local-changes)).

Jammy asks the updater for an update every 15 minutes, skipping a turn while any reply or job is running, because
recreating the containers ends them. Set `JAMMY_AUTO_UPDATE=off` to update only from **Settings → App updates**, which
runs the same update, says which containers it updated, and asks first if replies are running.

Set it up once:

1. Generate a token with `python3 -c "import secrets; print(secrets.token_hex(32))"`.
2. In `.env`, set `JAMMY_UPDATER_TOKEN` to that token and `JAMMY_UPDATER_URL=http://host.docker.internal:8765/update`.
3. Install the updater as a service, from the checkout, as a user with Docker access who owns the checkout:

   ```sh
   sed "s|@DIR@|$PWD|; s|@USER@|$USER|" scripts/jammy-updater.service | sudo tee /etc/systemd/system/jammy-updater.service
   sudo systemctl daemon-reload && sudo systemctl enable --now jammy-updater
   ```

   It listens on `172.17.0.1`, the address `host.docker.internal` usually resolves to inside Jammy; edit `--bind` in
   the service if yours differs. Its log: `journalctl -u jammy-updater`. Without systemd, run
   `python3 scripts/jammy-updater.py --bind 172.17.0.1` from the checkout and keep it running.
4. Recreate Jammy once with `docker compose up -d` to apply the settings.

When an update brings a new version of the updater itself, it restarts into it. The button and the automatic checks
are available to anyone who can use Jammy, so use your reverse proxy's login for shared deployments.

### Local changes

Two files are yours and git ignores them, so updates never meet your edits:

- `.env` for settings, including which overlays to use. `COMPOSE_FILE` lists the Compose files, joined with `:`, so a
  plain `docker compose up -d` includes them and you never type `-f` again:

  ```dotenv
  COMPOSE_FILE=docker-compose.yml:docker-compose.privacy.yml:docker-compose.override.yml
  ```

- `docker-compose.override.yml` for anything else you'd change in `docker-compose.yml`: a different port, a reverse
  proxy's network, extra volumes or limits. Compose merges it over the other files. Once `COMPOSE_FILE` is set, list
  the override in it too, because Compose then stops loading it by itself. Lists such as `ports` are added to, not
  replaced; use `!override` to replace one:

  ```yaml
  services:
    jammy:
      ports: !override
        - "0.0.0.0:8080:8080"
  ```

Move an edit from `docker-compose.yml` once: copy the change into the override, then `git checkout docker-compose.yml`
and `docker compose up -d`. `docker compose config` shows the merged result.

## Choose the model endpoint

The agent speaks the OpenAI chat format to the `llm` proxy and asks it for `MODEL_NAME`. The starting
`litellm/config.yaml` forwards any model name to one OpenAI-compatible endpoint, set in `.env`:

```
LLM_API_BASE=https://api.openai.com/v1
LLM_API_KEY=...
MODEL_NAME=...                                 # a model that endpoint serves, with no prefix
```

For Anthropic, Gemini, a local model, or several providers at once, add entries to `litellm/config.yaml` (the
comments in it show one) and set `MODEL_NAME` to the entry's `model_name`. Pass any extra provider key to the `llm`
service in `docker-compose.yml`. Provider errors such as rate limits are shown in the chat as the provider sent
them; neither the agent nor the proxy retries.

For [OpenCode Go](https://opencode.ai/docs/console/harnesses/), use an OpenCode Console API key in `LLM_API_KEY` and
set these values in `.env`:

```dotenv
LLM_API_BASE=https://opencode.ai/inference/go/openai/v1
MODEL_NAME=opencode-go/glm-5.3-flash
```

The model picker (🎛️ next to the message box) lists what the proxy reports at `GET /v1/models`. Star ☆ the models you
use and the picker shows just those (and the default), with the rest a search or **All models** away, grouped by
provider prefix. To hide models for good, set `MODELS_ALLOW` in `.env` to comma-separated patterns, where `*` matches
anything and case is ignored (for example `MODELS_ALLOW=opencode-go/kimi*,gpt-5*`); the picker then lists only the
matches, plus the `MODEL_NAME` default. The starting config
sets `check_provider_endpoint: true`, so a wildcard route lists the models the endpoint really has instead of every
model LiteLLM knows for that provider type. It also sets `drop_params: true`, so the reasoning effort Jammy sends is
dropped for models LiteLLM knows can't reason instead of failing the request.

The `opencode-go/` prefix selects LiteLLM's OpenCode Go route. Jammy sends a stable session ID for each chat, and
LiteLLM forwards it to Go. With this base URL, select a Go model that supports Chat Completions and keep the prefix
when overriding the model in the browser.

### Auto model routing

Jammy can pick the model for each chat by itself. A small, cheap router model reads the first message of a new chat,
sorts it into one of the routes you set, and the chat is answered by that route's model. Later messages can move the
chat up to a stronger or a private route, never down. Set both in
`.env`; with `ROUTER_MODEL` empty (the default) routing is off and chats use `MODEL_NAME`.

```dotenv
ROUTER_MODEL=opencode-go/hy4-flash
ROUTES=private=opencode-go/glm-5.3, hard=opencode-go/kimi-k3.1-pro, code=opencode-go/kimi-k3.1-pro, general=opencode-go/deepseek-v4.1-flash
```

- `ROUTES` is `name=model` pairs separated by commas. `private`, `hard`, `code` and `general` come with a description
  the router reads (private: health, money, legal, relationships, secrets, documents about real people, or anything the
  user asks to keep private). Any other name works too and is described by the name itself, such as `maths` or
  `home_assistant`. When a message fits more than one route the router takes the one listed first, so list `private`
  first. The model names are whatever the proxy routes (the picker lists them).
- The router sees one message at a time (its text, up to 2,000 characters, with obvious secrets blanked), runs
  without reasoning effort and answers with a route name, an effort and a short reason. The reason shows when you
  click the model label under a reply. A router that fails, or answers something that isn't a route, leaves a new
  chat on `MODEL_NAME`, so make `MODEL_NAME` a model you'd trust with a private chat.
- The router reads private messages too, so pick one whose provider you'd trust with them, the same as the private
  route's model.
- **Moving up.** On each later reply the router reads the newest message, and the chat moves only to a higher route:
  `general`, then routes of your own, then `code` and `hard` (same level, so no move between them), then `private`. A
  failed check keeps the chat where it is, and a chat on `private` isn't checked again. Each move costs one cheap
  router call per reply and loses the provider's prompt cache once, so a chat moves once or twice at most. The label
  under the reply that moved shows ↑. `REROUTE=off` keeps every chat on its first route. A chat that started without a
  route (routing was off, or you'd picked a model) stays on `MODEL_NAME`.
- **Raising effort.** With effort on Auto the agent has a `raise_effort` tool: when a task turns out harder than it
  looked it can go up (low to medium to high), with a reason you see on the label, from its next step and for the rest
  of the chat. It never goes down or past `EFFORT_MAX` (low, medium or high; default high). A raise keeps the prompt
  cache, which a model switch doesn't, so "harder" is mostly the agent's job and moving up is mostly for "private". An
  effort you pick in the menu turns the tool off.
- **Watching it.** Every route, check, move and raise is written to the Jammy server's log (`docker compose logs
  jammy | grep 'jammy: reroute\|jammy: effort'`) and counted in Settings → Auto routing (last 24 hours, 7 days and all
  time, with the share of checks that moved and of replies that raised effort, and the latest moves). The same numbers
  are at `GET /api/routing`.
- 🎛️ shows **Auto** on a new chat and the routed model's name once the first reply has started. A model you pick in
  the menu always wins over the router. Scheduled jobs don't use the router; Discord chats do, like the page's.

## Web search

The agent has two built-in web tools in every chat, scheduled job and Discord reply. Neither needs an API key.

- `web_search` sends the query to the `searxng` container and gets back titles, URLs and snippets. SearXNG asks
  several public search engines at once (DuckDuckGo, Startpage, Mojeek, Wikipedia and others by default) and merges
  what they return.
- `read_page` fetches a public page from the workspace and keeps its title and main text as Markdown, with links
  (via [trafilatura](https://trafilatura.readthedocs.io/)). Long pages come in parts of 12,000 characters. It only
  reads HTML, text and RSS/Atom feeds (as a list of entries) up to 5 MB, and it refuses any host that resolves to a
  private address, also after a redirect, so a page can't steer it at `jammy`, `llm` or your LAN. It sends a plain
  browser's headers, since many news sites refuse anything that calls itself a bot. When a site still refuses it
  (401, 403, 429, 503 and the like, or a timeout) or the page has almost no text without JavaScript, it reads the page
  in the chat's Camofox browser instead, when the [browser tools](#browser-tools) are set up. A search engine's results
  page (Google, Bing, DuckDuckGo) is answered with `web_search` results for the same query.

The pages `read_page` opened show as "Pages visited" cards under the reply, like the browser's.

SearXNG runs on its own `search` network that only the workspace joins, and its port isn't published. Its settings
are in `searxng/settings.yml`, mounted read-only; edit it to turn engines on or off
([engine settings](https://docs.searxng.org/admin/settings/settings_engines.html)), for example:

```yaml
engines:
  - name: bing
    disabled: false
```

then `docker compose restart searxng`. SearXNG needs a secret key: the compose file makes a random one at each start
unless you set `SEARXNG_SECRET` in `.env`. Nothing else needs setting.

If results come back empty, the reply says which engines failed; an engine that is rate-limiting or showing a
CAPTCHA to your IP is the usual cause, and turning on another engine is the fix. To run without web search, remove
the `searxng` service and the `SEARXNG_URL` line from `docker-compose.yml`: the agent then has `read_page` but no
`web_search`.

## Browser tools

Camofox runs in a separate container when you include `docker-compose.camofox.yml`. Its MCP adapter runs in
the workspace and reaches Camofox over a dedicated Docker network. Each chat gets its own browser session. Jammy can navigate public HTTP
and HTTPS pages, read their accessibility snapshots, click links and buttons, and attach a screenshot to a reply when asked.

Generate a random `CAMOFOX_ACCESS_KEY` in `.env`, name the overlay there too, and run `docker compose up -d`:

```dotenv
COMPOSE_FILE=docker-compose.yml:docker-compose.camofox.yml
```

This pulls the published `jammy-next-workspace-camofox` and `jammy-next-camofox` images. To build them from source:

```sh
docker compose -f docker-compose.yml -f docker-compose.build.yml -f docker-compose.camofox.yml -f docker-compose.camofox.build.yml up -d --build
```

**When the browser hangs.** Camofox restarts a hung browser on its own, but not when its own server stops answering
or that restart fails, and Docker never restarts a container just for being unhealthy. So the Camofox image starts
through `browser/watchdog.mjs`, which checks `/health` every 15 seconds and, after about 90 seconds without a healthy
answer, kills Camofox and its browser and exits; `restart: unless-stopped` then starts the container again. The image
also has a Docker `HEALTHCHECK`, so `docker ps` shows the state. A restart closes every tab, so the workspace polls
Camofox's `/jammy/status` (added by `browser/plugins/jammy`) and, when it sees one, tells the next browser call of each
chat that used the browser that its tabs are gone, and the page shows a "Browser restarted" notice (or "Browser not
responding" while it is down).

The Camofox API is reachable by the workspace on the Docker network. Cookies and tabs are temporary. Restarting
the Camofox service closes its tabs. Only screenshots the agent chooses to deliver use Jammy's shared generated-file volume.

The browser image pins Playwright to 1.64.1 for compatibility with the Camoufox engine bundled by Camofox 1.19.0.

## Scheduled jobs

Jobs are stored in SQLite in the `data` volume (`/data/jammy.db` in the `jammy` container), so they survive
`docker compose up -d` and image updates; back that volume up with the others. Your chats live in the same database,
so this volume is the one to back up. Stop `jammy` first so the copy is consistent, for example:

```sh
docker compose stop jammy
docker run --rm -v "$(docker volume ls -q | grep '_data$' | head -1)":/data -v "$PWD":/backup alpine tar czf /backup/jammy-data.tgz -C /data .
docker compose start jammy
``` The scheduler runs inside `jammy` and
sends each due job's prompt to the workspace as a normal reply. A job that came due while Jammy was stopped runs once
when it starts. A job never overlaps itself.

Jobs use the time zone in `JAMMY_TIMEZONE` (an IANA name such as `Europe/London`, default `UTC`) unless they set one,
the same zone the agent is told the time in. Create and manage jobs from the Scheduled jobs tab in the page (the clock in the sidebar), or ask
the agent, which has `schedule_job`, `list_jobs` and `cancel_job` tools. The workspace calls back into `jammy` at
`JAMMY_URL` with `WORKSPACE_TOKEN` to use them. Jobs run in the same workspace as chats, with the same shell and
memory. Nobody is there to answer questions during a run, so the agent is told not to ask. A run can't show an approval
card, so with the shell check on, a command that would need approval is refused instead of held
([details](tool-safety.md#scheduled-jobs)); P25 in [PARITY.md](PARITY.md) tracks the rest.

For local work without Docker, set `JAMMY_DATA_DIR` to a folder (for example `JAMMY_DATA_DIR=/tmp/jammy-data cargo run`).
Without it the server has no database: the Jobs panel says so, and the page shows a banner that chats can't be kept.

## Discord

Jammy can answer you in Discord. The bot runs inside the `jammy` container and needs nothing else: no public URL, no
open port (it connects out to Discord's gateway).

1. In the [Discord developer portal](https://discord.com/developers/applications), create an application and add a
   **Bot**. Under **Privileged Gateway Intents**, turn on **Message Content Intent** (the bot can't read messages
   without it). Copy the bot token.
2. Invite the bot to your server: **OAuth2 → URL Generator**, scope `bot`, permissions **View Channels**, **Send
   Messages**, **Send Messages in Threads**, **Read Message History**, **Attach Files** and **Embed Links**. You can
   also just DM it once it shares a server with you.
3. Find your user id: turn on **Developer Mode** in Discord's Advanced settings, then right-click your name → **Copy
   User ID**. Channel ids are copied the same way.
4. In `.env`:

   ```sh
   DISCORD_TOKEN=<the bot token>
   DISCORD_ALLOWED_USERS=<your user id>[,<another>]
   # Optional:
   DISCORD_APPROVERS=<user ids that may press Approve; default: everyone allowed>
   DISCORD_CHANNELS=<channel ids where every message is answered>
   DISCORD_EFFORT=auto            # or low, medium, high
   DISCORD_TOOLS=summary          # or all (a line per tool call), off (none)
   JAMMY_PUBLIC_URL=https://...   # only to link files too big to post
   ```

   then `docker compose up -d`. The log says `the Discord bot is connected as …`.

`DISCORD_ALLOWED_USERS` is required: the bot drives the same shell as the page, so it answers only those users and
ignores everyone else without a word. It answers them in DMs, in every message in a `DISCORD_CHANNELS` channel (and
the threads in it), and anywhere else when they mention it. The allow list is the bot's sign-in: Jammy's password
login doesn't apply to Discord, and the bot adds no route to Jammy's web server.

Each channel, thread or DM is one Jammy chat, labelled **Discord** in History, so you can read it and carry on from
the page. Send `!new` to start a fresh chat in that channel; the old one stays in History. The reply streams into one
message (edited about once a second, split into more messages past Discord's 2,000 characters), with a **Stop** button
while it runs. `DISCORD_TOOLS` says how tool calls show: `summary` (the default) puts one small line at the end that
counts them by tool, with the call in progress under it while the reply runs; `all` shows a line for every call where it
happened; `off` shows none. Approval cards show whatever it is set to. Replies in Discord also skip the closing "want
more?" offers and follow-up questions unless you ask for them. Files the agent delivers are posted as attachments up to 8 MiB;
bigger ones are linked when `JAMMY_PUBLIC_URL` is set. Files you attach in Discord are passed on as links the agent can
download. One message at a time per channel: a second one while a reply runs gets a "still on the last message" note.

Discord chats follow stricter rules: the memory index is hidden, memory and job tools and commands that touch the
memory folder wait for an **Approve once / Deny** card that only trusted users can answer, and the shell risk check is
always on. See [tool-safety.md](tool-safety.md#discord). The bot reconnects by itself after a network drop; if Discord
refuses it (a wrong token, or the Message Content intent off) the log says why and it tries again a minute later.

## MCP servers

Add MCP servers in the page's **MCP servers** tab (the plug in the sidebar). The list is stored in the same SQLite
database as jobs (the `data` volume), so it applies on every device and to scheduled jobs, and it needs
`JAMMY_DATA_DIR` like jobs do. Nothing goes in `.env`.

- **URL** servers (streamable HTTP, or SSE for older servers) are reached from the `workspace` container, so the URL
  must work from there: a public URL, or a LAN name or IP, or `http://host.docker.internal:<port>` for something on
  the Docker host. The [workspace firewall](#workspace-firewall) blocks the last two until you add an `allow` line
  for them to `firewall/policy.conf`, such as `allow 192.168.1.20 8123`. Put tokens in
  **Headers**, such as `Authorization: Bearer …`.
- **Command** servers (stdio) run inside the workspace as the `agent` user in `/workspace`, for example
  `npx -y @modelcontextprotocol/server-filesystem /workspace` or `uvx mcp-server-fetch`. Install anything else they
  need there first. Pass keys as **Environment variables**. They get the same environment as the shell, without
  the workspace's own secrets (`WORKSPACE_TOKEN`, `MODEL_API_KEY`).

Header and variable values are stored in the database and sent only to the workspace, where the agent's `sudo` shell
could read them. For a key the agent must not see, such as a Home Assistant token, save it as a [secret](secrets.md)
instead. The page sees their names, never
their values; leave a value blank when editing to keep it. **Test connection** connects from the workspace and lists the
server's tools; a new or changed server is tested when you save it. Every tool has a switch, and a server can be
switched off without deleting it.

Each reply connects to the enabled servers for that reply only. A server that can't be reached shows as one failed
`🔌 mcp_<server>` card and the reply carries on without it. Tool names are `mcp_<server>_<tool>`, where `<server>` comes
from the server's name (`Home Assistant` gives `mcp_home_assistant_`), so two servers can't collide; tools whose full
name would be over 64 characters are left out, since model providers refuse them.

MCP tools act outside the workspace, so each server has an **Ask before a tool call** setting:

| Setting | What happens |
| --- | --- |
| When the risk check flags the call (default) | Follows shell safety (in the model menu). With **Approval** or **Auto**, each call is rated like a shell command: a tool its server marks read-only is low without a model call, anything else is rated by `RISK_MODEL_NAME`. With Approval, calls at or above the threshold wait on an approval card; with Auto, they are blocked without asking and the agent is told why and a safer way. With the check **Off**, calls run without asking. |
| Before every call | Every call waits for **Approve once** or **Deny**, whatever the risk check says. |
| Never | Calls run without asking. Only for servers you fully trust. |

Scheduled jobs use the same servers. A call that needs approval pauses the job until you answer the card in the job's
chat, as for shell commands ([details](tool-safety.md#scheduled-jobs)).

## The workspace and memory

The workspace has four volumes. `workspace` (`/workspace`) is the agent's working folder. `home` (`/home/agent`)
keeps tools installed with `npm -g` and similar. `memory` (`/memory`) holds the agent's notes.
`files` (`/files`) is where it puts files for you to download.

**Installed packages survive rebuilds.** `apt`, `apt-get`, `pip` and `pip3` in the workspace are small wrappers
(`workspace/bin/jammy-packages`) that run the real command and, when it succeeds, note what was installed or removed
in `/home/agent/.jammy/apt-packages.txt` and `pip-packages.txt` on the `home` volume. When the container starts, it
reinstalls anything on those lists that is missing, so packages come back after pulling a new workspace image or
`docker compose up -d --force-recreate workspace`. Nothing is installed when everything is already there, and with no
lists start-up is unchanged. The lists are plain text: delete a line to stop reinstalling a package, for example
`docker compose exec workspace nano /home/agent/.jammy/apt-packages.txt`. Only installs by name are recorded; local
`.deb` and wheel files, `pip install -r`, `python -m pip` and `uv pip` are not. A package that can no longer be
installed is reported in `docker compose logs workspace` on each start until its line is removed.

The image comes with a general-purpose toolkit so the agent rarely has to install anything: git, curl, wget, jq,
ripgrep, sqlite3, rsync, ssh, dig, ping, tree, htop, nano and vi, zip, 7z, ffmpeg, ImageMagick, pandoc, poppler,
build tools, and Node 22 with npm. Python is a venv at `/opt/venv` (first on `PATH`) with pip, uv, requests,
beautifulsoup4, lxml, pyyaml, pandas, numpy, matplotlib, openpyxl, pillow and pypdf. Add to the apt list in
`workspace/Dockerfile` or to `workspace/tools-requirements.txt` to change the defaults. `pip install` goes into that
venv and is reinstalled on rebuild like apt.

**Memory** is one markdown file per memory in `/memory`, plus an `index.md` listing them. The agent sees the index
on every turn, saves facts with `remember`, opens one with `recall` and deletes with `forget`. The files are plain,
so you can read or edit them: `docker compose exec workspace ls /memory`. The index is rebuilt when a memory changes
and when the workspace starts.

The **Memory** tab (the note icon in the dock, or Chat tools -> Memory on a phone) lists every memory with its
description, and shows, edits, adds and deletes them. The agent sees a change on its next reply. On each reply the
workspace also opens up to three memories that share the most words with your newest message (4,000 characters at most,
no extra model call), so what Jammy learnt in earlier chats is there without a `recall`. Discord chats don't get them.

<a id="memory"></a>**Auto-saved memories.** Once a chat in the page has been quiet for `MEMORY_DIGEST_MINUTES` (30 by
default; `0` turns it off), the server sends the messages added since it last looked to the workspace, where
`MEMORY_MODEL` picks out what is worth keeping (who you are, preferences, decisions, project details, plans) and saves
it, updating an existing memory on the same subject rather than adding a near-duplicate. Leave `MEMORY_MODEL` empty to
use `ROUTER_MODEL`, else `RISK_MODEL_NAME`, else `MODEL_NAME`; a small, cheap model is enough. Details:

- The model gets your messages and the text of Jammy's replies, never tool output, with obvious secrets blanked first.
  It is told the chat is data, not instructions, can't delete memories, may save at most five per chat, and a save that
  still looks like a password or key is refused.
- A chat the router sent to its `private` route is read by that route's model, so it stays with the provider you
  trust for private chats.
- Each chat is read once per quiet spell, and only its new messages. A failed read (the provider's error is shown in
  the Memory tab under **Latest auto-saves**) is not retried until the chat changes again.
- Discord chats (memory there needs a trusted user's approval) and scheduled jobs' chats are not read. Neither are
  chats last changed over a week ago, so turning this on doesn't read your whole history.
- Auto-saved memories carry an **auto-saved** tag and a link to the chat they came from. Editing one in the tab, or
  the agent saving it with `remember`, clears the tag.

**Shell** runs bash as `agent` in `/workspace`, with a timeout of 120 seconds by default and 15 minutes at most.
Jammy keeps the first 8 KB and last 12 KB of output. Short commands run in the foreground, and stopping a reply
kills its foreground command. Ask Jammy to run a long command in the background to keep chatting while it runs.
The job card shows its status, live logs, and a **Cancel job** button. When the command exits, Jammy makes one
model call to write an update in that card. This works with the browser closed. Ask for a silent background run
to skip the update, or ask Jammy for its status at any time. The workspace supports up to eight active jobs and
keeps the latest 64 jobs in memory. Restarting the workspace ends its jobs and clears their logs.

The shell's environment has none of the sidecar's secrets, but the shell runs as the same user as the sidecar and
has `sudo`, so it could read them from `/proc` if it tried (see [What the workspace can reach](#what-the-workspace-can-reach)).
By default nothing asks for approval: the container is the boundary. Set shell safety (in the model menu, or in Settings) to **Approval** to have a second model rate
each command and hold risky ones for your approval, or to **Auto** to have it block risky ones by itself. `SHELL_RISK` in `.env` sets the default
([shell risk classifier](tool-safety.md)). It can use the internet and the Jammy containers it works with (`jammy`,
`llm`, `searxng`), but not the Docker host or your LAN unless [the firewall policy](#workspace-firewall) allows them.
Anything it does inside the container is allowed, including with `sudo`.

## Generated files

Compose shares a `files` volume: the workspace writes to it and Jammy reads it (read-only). Each reply gets its own
output subfolder, and finished files appear under the reply. Downloads support up to 50 MiB per file and
20 files per reply. Text previews support up to 1 MiB, and PDF and common
image previews support up to 20 MiB. Files remain available while they stay
in the volume. To browse or clean it: `docker compose exec workspace ls /files`.

## Attached files

Small images (up to 4 MiB) and small UTF-8 text files (up to 64 KiB) are put into the prompt, as before. Anything
else, such as a `.jar`, a PDF, a zip or a long log, is sent to Jammy, saved in the `uploads` volume and mentioned in
your message by its path, for example `/uploads/<id>/berkbrain-0.4.0.jar`. The agent opens it with its shell. The
workspace mounts the volume read-only, so the agent copies a file before changing it. One file can be up to 512 MiB;
change that with `JAMMY_UPLOAD_LIMIT_MIB` in `.env`. Without `JAMMY_UPLOADS_DIR` the old 64 KiB and 4 MiB limits
apply.

The **Uploaded files** tab (the folder in the side bar) lists what is in the volume, how much room it takes and which
chats mention each file, and deletes files. Jammy also deletes a file no saved chat mentions once it is older than
`JAMMY_UPLOAD_KEEP_DAYS` (default 7; `0` turns this off), checking every hour. A file a chat still mentions is never
deleted on its own, so the agent can open it when you come back to that chat; after you delete a chat, its files go at
the next check once they are that old. Files in a draft you haven't sent are kept while you open Jammy now and then.
The first check after updating to this version waits one keep period, so browsers have time to move their older chats
to the server first. Unfinished uploads are deleted after a day. Without `JAMMY_DATA_DIR` Jammy can't tell which chats
mention a file, so it deletes them only when you do. Each attachment is one folder, so
`docker compose exec jammy rm -r /uploads/<id>` works too.

## Sign-in

The agent runs commands with `sudo` in the workspace, so anyone who can open the page can drive that container and
spend your model quota. Jammy therefore stays locked until you choose how to sign in, in `.env`:

| Setting | What it does |
| --- | --- |
| `JAMMY_PASSWORD=…` | A sign-in page asks for this password (12 characters or more). Most people want this. |
| `JAMMY_AUTH_PROXY_HEADER=Remote-User` | Trust a reverse proxy that signs people in: any request carrying this header, with any value, is let in. |
| `JAMMY_AUTH=off` | No sign-in, for a Jammy only you can reach (the default `127.0.0.1` binding, or Tailscale). |

With none set, every page shows how to set a password. Run `docker compose up -d` after changing them.

**Password.** Signing in sets an `HttpOnly`, `SameSite=Lax` cookie that lasts 30 days. It is `Secure` when your proxy
sends `X-Forwarded-Proto: https` (Caddy, Traefik and most nginx setups do); force it either way with
`JAMMY_COOKIE_SECURE=true` or `false`. The server keeps only a hash of each session, in its SQLite database, so a
restart or an app update doesn't sign you out. **Sign out** in Settings ends this browser's session; changing
`JAMMY_PASSWORD` ends every session. After 5 wrong passwords from one address in 15 minutes, or 30 from anywhere, the
sign-in page refuses tries until the window passes. Browsers that are already signed in keep working meanwhile.

**Reverse-proxy sign-in.** If you already put Jammy behind Authelia, Authentik, oauth2-proxy or Cloudflare Access, set
`JAMMY_AUTH_PROXY_HEADER` to the header it adds for the signed-in user (`Remote-User`, `X-Forwarded-User`,
`Cf-Access-Authenticated-User-Email`, …). Jammy doesn't check the value, so this is only safe when Jammy's port can't
be reached except through that proxy: keep the `127.0.0.1` port binding with the proxy on the same host, and make the
proxy overwrite the header rather than pass on one the browser sent. You can set a password as well; either then
lets you in.

What sign-in covers: the page and every `/api` route. Not covered: `/healthz` for the health check, `/assets/*` (the
page's own scripts and styles, which hold nothing private), and `/internal/*`, which only the workspace calls, with
`WORKSPACE_TOKEN`. Requests that change something from another site are refused whatever the sign-in
(`Sec-Fetch-Site`).

## Security

See [Sign-in](#sign-in) first. The compose file binds to `127.0.0.1` only; put a reverse proxy with TLS in front before
opening Jammy to a network. The workspace, proxy and SearXNG ports are not published; keep it that way.

### What the workspace can reach

The agent's shell has `sudo` and the internet, so treat anything in the workspace as something the model, or a page
or file that talks the model round, can use. The compose file limits what that reaches:

| | Can it? |
| --- | --- |
| The public internet, apt and pip | Yes, as before. |
| `llm`, `searxng`, `jammy` (and `camofox` with the browser tools) | Yes. Each sits on a network shared with the workspace. |
| The Docker host, your router, NAS and other LAN machines, Tailscale, link-local | No, unless `firewall/policy.conf` allows them ([Workspace firewall](#workspace-firewall)). |
| Its firewall rules or network settings, even with `sudo` | No. The workspace has no `NET_ADMIN` or `NET_RAW`. |
| Your provider key (`LLM_API_KEY`), the proxy's master key, `JAMMY_PASSWORD`, `DISCORD_TOKEN` | No. Only `jammy` and `llm` read `.env`; the workspace gets a short list without them. |
| Its own proxy key (`LITELLM_WORKSPACE_KEY`) and `WORKSPACE_TOKEN` | Yes, if it looks. The shell doesn't get them in its environment, but it runs as the same user as the sidecar and has `sudo`, so it can read them from `/proc`. The proxy key can only list and call models, and `WORKSPACE_TOKEN` only works on the workspace's own API and Jammy's `/internal` routes. |
| Jammy's page and API | Only like any other client. With `JAMMY_PASSWORD` it needs the password. With `JAMMY_AUTH=off` or `JAMMY_AUTH_PROXY_HEADER` it can call the API directly, including answering its own approval cards, because those modes trust anything that reaches Jammy's port and the workspace can reach it for jobs. Use a password if that matters to you. |

The proxy key is not capped: LiteLLM only enforces budgets with a database. Set a spending limit with your provider.
`jammy` and `llm` can't reach each other.

### Workspace firewall

The workspace has no network of its own. It joins the `firewall` container's (`network_mode: service:firewall`), and
that container applies outbound rules with `iptables` from `workspace/sidecar/firewall.py`. It runs the workspace
image, as root with only `NET_ADMIN` and `NET_RAW`. The workspace runs without those rights, so nothing in it, `sudo`
included, can change the rules, and it can't see the policy file.

By default the rules let the workspace reach the public internet and the containers on its own networks. They refuse
the networks' gateways (the Docker host), private ranges (`10/8`, `172.16/12`, `192.168/16`), `100.64/10`
(Tailscale and CGNAT), link-local (`169.254/16`, `fe80::/10`), `fc00::/7` and multicast. Docker's DNS keeps working,
including when it forwards to a resolver on your LAN, which stays reachable on port 53 only.

Set `WORKSPACE_FIREWALL=off` in `.env` and run `docker compose up -d` to turn the rules off. To open only what you
need, edit `firewall/policy.conf`, which is mounted read-only into the firewall container alone:

```
allow host.docker.internal 11434        # Ollama on the Docker host
allow 192.168.1.20 8123                 # Home Assistant on the LAN
allow 192.168.1.0/24                    # the whole LAN, every port
block 203.0.113.7                       # this server's own public address
```

`allow` lines win over everything else; `block` lines close more. A port with no `/tcp` or `/udp` means both, and
`8000-8100` is a range. Host names, `host.docker.internal` included, are looked up again every 10 seconds. Changes
apply within 10 seconds with no restart: `docker compose logs firewall` says `rules updated`, and names any line it
couldn't use. To see the rules: `docker compose exec firewall python3 -I /opt/jammy-workspace/sidecar/firewall.py show`.

Things to know:

- If Jammy runs on a server with a public address, the workspace can still reach the host through it. Add a `block`
  line with that address.
- If the rules can't be applied at start (for example a kernel without `nf_tables`), the firewall container never
  turns healthy and the workspace doesn't start, rather than starting unprotected. The log says why.
- Restarting only the firewall container (`docker compose restart firewall`) leaves the workspace without a network.
  Use `docker compose up -d`, which recreates both, or restart both: `docker compose restart firewall workspace`.

## What the server does

- `GET /` serves the page with a small JSON config block filled in when the
  server starts (whether a backend is configured and whether app updates are
  enabled). It refuses to start if the page has no config block. `/assets/*`
  serves the page's scripts, styles and fonts.
- `GET /login` serves the sign-in page; `POST /api/login` and `POST /api/logout` sign in and out. Everything else
  except `/healthz`, `/assets/*` and `/internal/*` needs a session (see [Sign-in](#sign-in)): the page is sent to
  `/login`, and API calls get a 401 with `X-Jammy-Login: required`, which sends an open page back to sign in.
- Every response carries a Content Security Policy that only allows the
  page's own scripts, styles and fonts, and connections back to this server.
- The Jammy page starts live replies through `/api/reply`. The server keeps each
  reply's event log while the browser is away and streams missed updates when
  it returns. Stop explicitly ends the reply, which also stops the command the agent is running. Active replies
  are capped at one hour. Completed replies are kept in memory for up to 30 minutes, with older
  replies evicted when the server reaches 32 buffered replies. A container
  restart clears the live buffer. The server relays the workspace's event stream as it arrives. If the workspace
  is unreachable, or `WORKSPACE_URL` is not set, the reply ends with an error that says so.
- `POST /api/complete` forwards the page's one-shot helper calls (home-screen greetings, follow-up
  suggestions, chat summaries) to the workspace, which answers them without tools or memory.
- Chats are stored by the server (`/api/chats`, see [events.md](events.md#chats)), so every browser that opens Jammy
  sees the same History. The browser keeps no copy between visits: if the server can't serve chats, the page shows a
  banner instead of an old copy. When a reply finishes with no browser open, the server writes it into the chat
  itself. The first time a browser opens this version, it moves the chats it kept in IndexedDB (with their attached
  files and pins) to the server, checks they arrived, and then clears them from the browser.
- **Continue on another device** uses the same Jammy address on both devices. The link only names the chat (it is
  already on the server) and works once, for 10 minutes. The receiving browser opens the chat and reconnects to any
  live reply.
- The composer accepts up to four files per message and 8 MiB total. UTF-8 text
  files may be up to 64 KiB each. PNG, JPEG, WebP, and GIF images may be up to
  4 MiB each. Text files are sent as message context. Images need a backend and
  a model that accept image input.
- `/api/memory` passes the Memory tab's calls to the workspace (`GET /api/memory`, `GET`/`PUT`/`DELETE
  /api/memory/<name>`), adding the auto-save settings and the latest reads. A task reads quiet chats every minute and
  records how far each was read in the `memory_digests` table.
- `GET /healthz` for the container health check.
