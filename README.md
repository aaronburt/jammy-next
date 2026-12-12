<div align="center">

# Jammy

**A self-hosted chat app with an agent behind it.** Talk to any model, and let it run real commands in its own Linux box, remember things between chats, and work on a schedule while you're away.

[![Build](https://github.com/aaronburt/jammy-next/actions/workflows/docker.yml/badge.svg?branch=main)](https://github.com/aaronburt/jammy-next/actions/workflows/docker.yml)
[![Last commit](https://img.shields.io/github/last-commit/aaronburt/jammy-next?logo=github)](https://github.com/aaronburt/jammy-next/commits/main)
[![Images on GHCR](https://img.shields.io/badge/images-ghcr.io-2088FF?logo=docker&logoColor=white)](https://github.com/aaronburt?tab=packages&repo_name=jammy-next)
[![Rust](https://img.shields.io/badge/server-Rust%20%2B%20Rocket-CE422B?logo=rust&logoColor=white)](server/)
[![Python](https://img.shields.io/badge/agent-Pydantic%20AI-3776AB?logo=python&logoColor=white)](workspace/)
[![LiteLLM](https://img.shields.io/badge/models-any%20via%20LiteLLM-7C3AED)](docs/docker.md#choose-the-model-endpoint)
[![No build step](https://img.shields.io/badge/page-plain%20JS%2C%20no%20build-F7DF1E?logo=javascript&logoColor=black)](web/)

<img src="docs/images/chat.png" alt="Jammy answering a question about disk usage after running a shell command, with a table, a code block and follow-up suggestions" width="860">

</div>

Jammy is a chat window with a jam-jar personality. Behind it, a Pydantic AI agent has a real shell in an Ubuntu container, keeps file-based memory, and can run prompts on a cron schedule. Replies are kept on the server, so closing the tab doesn't lose them, and you can pick a chat up on another device.

It runs as a handful of small containers, talks to any OpenAI-compatible endpoint (or Anthropic, Gemini, a local model and so on, through [LiteLLM](https://docs.litellm.ai/)), and needs no build step: pull the images, fill in `.env`, start it.

> **Status:** early, and moving fast. The core loop works: streaming replies, shell tools, memory, scheduled jobs, approvals, MCP servers, web search and optional browser tools. Discord works too ([setup](docs/docker.md#discord)). Not built yet: compaction. [docs/PARITY.md](docs/PARITY.md) is the checklist of what's left. This is a separate project from the original [Jammy](https://github.com/aaronburt/jammy) and has no Hermes in it.

## Contents

- [What it does](#what-it-does)
- [Quick start](#quick-start)
- [Architecture](#architecture)
- [Configuration](#configuration)
- [Optional extras](#optional-extras)
- [Develop](#develop)
- [Documentation](#documentation)

## What it does

<table>
<tr>
<td width="50%" valign="top">

**An agent with a real shell**<br>
Jammy runs commands in an Ubuntu workspace as a user with `sudo`. The toolkit is already installed: git, curl, ripgrep, jq, Node 22, Python with a ready-to-use venv (pandas, numpy, matplotlib and friends), ffmpeg, pandoc, ImageMagick, SQLite and more. Long commands run in the background while you keep chatting, with live logs and a **Cancel job** button.

</td>
<td width="50%" valign="top">

**Tool calls you can follow**<br>
Thinking and tool calls stream into the reply as they happen. Fold them away or open them to see the command and what it printed. **Stop** kills the command that's running.

</td>
</tr>
<tr>
<td colspan="2" align="center"><img src="docs/images/progress.png" alt="A reply in progress: the thinking panel is open and a shell command is shown as running" width="720"></td>
</tr>
<tr>
<td width="50%" valign="top">

**Approval before risky commands**<br>
Optional, off until you turn it on. Pick a mode under **Shell safety** in the model menu (or Settings). In both checked modes a second model rates each shell command against what you asked for, and ordinary ones run. **Auto** blocks risky ones by itself, with no clicks, and tells the agent why and a safer way to do it. **Approval** pauses the reply on a card showing the command and the reason until you choose **Approve once** or **Deny**. Every shell call shows its rating and what was decided. The choice is kept by the server, so it applies on every device and to scheduled jobs. [How it works](docs/tool-safety.md).

</td>
<td width="50%" valign="top">

<img src="docs/images/approval.png" alt="An approval card for 'curl ... | sh' rated high risk, with Approve once and Deny buttons" width="420">

</td>
</tr>
<tr>
<td colspan="2" valign="top">

**Scheduled jobs**<br>
Run a prompt on a cron schedule with nobody watching. Add, edit, pause, run and stop jobs from the **Scheduled jobs** tab in the sidebar (the clock), use **Schedule…** on a saved task, or just ask: *"every weekday at 9, check the backups"*. Each run is added to the job's own chat, which shows in History with a **Scheduled** label (**Open chat** goes straight to it). [Details](docs/events.md#scheduled-jobs).

</td>
</tr>
<tr>
<td colspan="2" align="center"><img src="docs/images/jobs.png" alt="The Scheduled jobs tab: three jobs with next and last run times and Open chat, Run now, Pause, Edit and Delete buttons, a form for a new job, and History showing the jobs' chats with a Scheduled label" width="720"></td>
</tr>
<tr>
<td colspan="2" valign="top">

**MCP servers**<br>
Give Jammy more tools from any MCP server: your smart home, calendar, code host or a database. Add a server in the **MCP servers** tab (the plug in the sidebar) by URL (streamable HTTP or SSE, with optional headers such as a bearer token) or by command (stdio, run inside the workspace, with optional environment variables). Each server can be switched on or off, tested, and has a switch per tool. Its tools appear as `mcp_<server>_<tool>` cards in replies. They act outside the workspace, so each server chooses when to ask first: when the risk check flags a call, before every call, or never. Secrets stay on the server and are never shown again. [Details](docs/docker.md#mcp-servers).

**Secrets**<br>
Let Jammy's scripts use keys and addresses, such as your Home Assistant token, without the agent ever seeing them. Save them under **Secrets** in the plug tab. The agent writes a bash script that uses `$HA_TOKEN`, a leak check blocks scripts that would print or send a secret, and you approve the rest (once, or always for that exact script). A separate runner container runs it with the real values and hides them in the output. [Details](docs/secrets.md).

</td>
</tr>
<tr>
<td colspan="2" align="center"><img src="docs/images/mcp.png" alt="The MCP servers tab: Home Assistant connected with 6 of 7 tools on and a list of tool switches, a stdio Files server, and a form to add a server by URL with headers" width="720"></td>
</tr>
</table>

And the rest:

- **Memory.** The agent saves facts with `remember`, looks them up with `recall` and drops them with `forget`. Once a chat goes quiet, a cheap model also saves its key facts by itself ([details](docs/docker.md#memory)), and each reply opens the memories that fit your message. They're plain markdown files in a volume, and the Memory tab lists, edits and deletes them.
- **Live replies that survive a closed tab.** Replies run on the server and catch up when the browser comes back. A reply that finishes with every tab closed is saved by the server. Several chats can have replies running at once.
- **Chats on the server.** Every browser sees the same History, with pinning and message search, plus **Branch here**, `@` to attach an earlier chat, saved tasks and **Start fresh with a summary**. Drafts stay in the browser you typed them in. Chats saved in a browser by an older version move to the server the first time it opens. [Details](docs/events.md#chats).
- **Continue on another device.** Chats are already everywhere; a link in the chat header opens this one, and any live reply, on another device (valid for 10 minutes, one claim each).
- **Files in and out.** Attach text, images or anything else up to 512 MiB (the agent finds it under `/uploads`; the Uploaded files tab shows what they take up and cleans them out), and download or preview what it makes: PDFs, images and text.
- **Question cards, follow-ups and reply actions.** Tap an option when Jammy offers choices, pick a suggested follow-up, or download, quote and save code from a reply.
- **Web search built in.** The agent searches the web through a self-hosted SearXNG container and reads pages as clean text, in chats, scheduled jobs and Discord. No API keys. [Details](docs/docker.md#web-search).
- **Optional browser tools.** Add the Camofox container and Jammy can read public pages, follow links and attach screenshots.
- **Any model, honest errors.** Whatever the provider says (rate limit, bad key) is shown as it came. There are no retries.
- **Light and dark.** Follows your system, with a toggle.

<details>
<summary><b>More screenshots</b></summary>
<br>

| New chat | Dark mode |
| --- | --- |
| <img src="docs/images/home.png" alt="The new-chat screen with a greeting and starter prompts"> | <img src="docs/images/dark-mode.png" alt="A scheduled-job conversation in dark mode"> |

<img src="docs/images/settings.png" alt="The settings drawer: model name, personality, greetings, thinking display and follow-up suggestions" width="560">

</details>

## Quick start

You need Docker with Compose, and an API key for a model endpoint.

```sh
git clone https://github.com/aaronburt/jammy-next && cd jammy-next
cp .env.example .env     # then fill it in: the model endpoint and three secrets
docker compose pull && docker compose up -d
```

Open <http://localhost:8080>.

In `.env`, generate the three secrets and point Jammy at your model:

```sh
python3 -c "import secrets; print(secrets.token_hex(32))"     # WORKSPACE_TOKEN
echo "sk-$(python3 -c 'import secrets; print(secrets.token_hex(24))')"   # LITELLM_MASTER_KEY
echo "sk-$(python3 -c 'import secrets; print(secrets.token_hex(24))')"   # LITELLM_WORKSPACE_KEY (a different one)
```

```dotenv
LLM_API_BASE=https://api.openai.com/v1    # any OpenAI-compatible base URL
LLM_API_KEY=sk-...
MODEL_NAME=your-model-name                 # a model that endpoint serves
```

For Anthropic, Gemini, a local model, several providers at once, or [OpenCode Go](docs/docker.md#choose-the-model-endpoint), see the model endpoint notes.

**Images.** GitHub Actions publishes `ghcr.io/aaronburt/jammy-next` and `ghcr.io/aaronburt/jammy-next-workspace` (plus `-workspace-camofox` and `-camofox` for browser tools). Every push to `main` publishes `latest` and a tag per commit, a `v*` release publishes its version, and a pull request from this repository publishes `pr-<number>`. Choose one with `JAMMY_TAG`:

```sh
JAMMY_TAG=pr-<number> docker compose pull && JAMMY_TAG=pr-<number> docker compose up -d   # try a pull request
```

If `docker compose pull` is refused, the package is still private on GitHub: run `docker login ghcr.io`, or set the package's visibility to Public under its package settings.

**Build it yourself instead:**

```sh
docker compose -f docker-compose.yml -f docker-compose.build.yml up -d --build
```

**Update:** run the small [host-side updater](docs/docker.md#updates) as a service and Jammy keeps itself up to date: every 15 minutes, while no reply is running, it moves this checkout to the commit the newest images were built from and recreates every container that changed, rolling back if one doesn't come up healthy. **Settings → App updates** runs the same update on demand. By hand: `git pull && docker compose pull && docker compose up -d`. Keep your own Compose changes in `docker-compose.override.yml`, not in `docker-compose.yml`, so updates never meet a local edit ([Local changes](docs/docker.md#local-changes)).

> **Sign-in:** the agent has `sudo` in its container, so Jammy stays locked until you set `JAMMY_PASSWORD` (12 characters or more) in `.env`. Behind a sign-in proxy such as Authelia or Cloudflare Access you can set `JAMMY_AUTH_PROXY_HEADER` instead. The compose file binds to `127.0.0.1` only. See [Sign-in](docs/docker.md#sign-in).

## Architecture

```mermaid
flowchart LR
    B["Browser<br/>plain-JS page"] -->|":8080 only published port"| J
    subgraph compose["docker compose"]
        J["<b>jammy</b><br/>Rust + Rocket on Alpine<br/>page, live replies, jobs, files<br/>SQLite for jobs and MCP servers"]
        W["<b>workspace</b><br/>Ubuntu + Pydantic AI agent<br/>shell with sudo, memory, tools<br/>behind the firewall container"]
        L["<b>llm</b><br/>LiteLLM proxy<br/>holds the provider key"]
        S["<b>searxng</b><br/>self-hosted web search"]
        C["<b>camofox</b> (optional)<br/>headless browser"]
        J -->|"events over SSE<br/>shared token"| W
        W -->|"OpenAI-style calls"| L
        W -->|"web_search"| S
        W -.->|"browser tools"| C
        W -.->|"schedule_job, list_jobs"| J
    end
    L --> P["Your model provider"]
```

| Container | What it is | What it can reach |
| --- | --- | --- |
| **jammy** | A small Rust ([Rocket](https://rocket.rs/)) server that serves the page, keeps live replies, stores scheduled jobs and MCP servers in SQLite and runs the scheduler, hands chats between devices and serves generated files. It is the only published port, and it has no provider keys. | The workspace (not the proxy), Discord, the updater |
| **workspace** | An Ubuntu box running the agent ([Pydantic AI](https://ai.pydantic.dev/)) and its shell as a user with `sudo`. It has no Docker socket and no host mounts, only named volumes, and no right to change its network. It holds its own proxy key, which can only list and call models, not your provider key. The shell could read that key and `WORKSPACE_TOKEN` if it tried, so the container is the safety boundary ([details](docs/docker.md#what-the-workspace-can-reach)). | The proxy, SearXNG, Jammy for jobs, and the public internet (and MCP servers), but not the Docker host or your LAN unless you allow them |
| **firewall** | Owns the workspace's network and its outbound rules, read from `firewall/policy.conf`, which the workspace can't see or change. `WORKSPACE_FIREWALL=off` turns the rules off ([details](docs/docker.md#workspace-firewall)). | Nothing of its own |
| **llm** | A [LiteLLM](https://docs.litellm.ai/) proxy. It holds your provider key and the master key, and turns the agent's OpenAI-style calls into whatever your provider speaks. Only the workspace can reach it. | Your model provider |
| **searxng** | A [SearXNG](https://docs.searxng.org/) metasearch engine behind the agent's `web_search` tool, on a network shared only with the workspace. No API keys. | Public search engines |
| **camofox** *(optional)* | A headless browser on a private network shared only with the workspace. | The public web |

Every model call goes through the proxy, so provider keys live in exactly one container. Each service in `docker-compose.yml` lists only the variables it needs, so a secret reaches only the container that uses it.

The page is plain ES modules with no build step and a strict Content Security Policy. Its libraries and fonts are bundled, so it makes no third-party requests.

```
web/          the page: index.html and assets/ (jammy.css, js/ modules, vendored marked and DOMPurify, fonts)
server/       the Rocket server (replies, jobs, store, outputs, handoff, updates)
workspace/    the workspace image: the agent sidecar (Python), its shell, memory and job tools, and tests
litellm/      the proxy's routes and who may call it
firewall/     what the workspace may reach on your host and LAN
searxng/      the web search container's settings
browser/      the optional Camofox image
scripts/      the host-side updater
docs/         guides and the roadmap
```

## Configuration

Everything is set in `.env` (copy [`.env.example`](.env.example)) and applied with `docker compose up -d`. You never edit
`docker-compose.yml` for a setting: the `jammy` and `llm` containers read all of `.env`, and the workspace gets only the
few settings its agent uses, so its `sudo` shell never sees your provider key or password.

| Variable | Required | Meaning |
| --- | --- | --- |
| `WORKSPACE_TOKEN` | yes | Shared secret between the `jammy` and `workspace` containers. |
| `LITELLM_MASTER_KEY` | yes | The proxy's admin key. The workspace never gets it. Must start with `sk-`. |
| `LITELLM_WORKSPACE_KEY` | yes | The workspace's key for the proxy, which can only list and call models. Must start with `sk-` and differ from the master key. It has no spending cap, so set one with your provider. |
| `LLM_API_BASE` | yes | The model endpoint the proxy forwards to: any OpenAI-compatible base URL. |
| `LLM_API_KEY` | yes | The API key for that endpoint. |
| `MODEL_NAME` | yes | The default model the agent asks for. Each browser can pick another from the proxy's list with 🎛️ next to the message box. |
| `MODELS_ALLOW` | no | Limits the 🎛️ list to names matching these comma-separated patterns (`*` matches anything), e.g. `opencode-go/kimi*,gpt-5*`. Empty lists every model. `MODEL_NAME` stays the default either way. |
| `JAMMY_TIMEZONE` | no | An IANA time zone such as `Europe/London` (default `UTC`). The agent is told the time in it, and scheduled jobs use it when they name none. |
| `SHELL_RISK` | no | The default for the shell safety check until you choose in the page: `off` (default), `approval` (ask for high risk; `auto` and `high` are old names for it), `medium` (ask for medium and high) or `hands-off` (Auto: block high risk without asking). [Details](docs/tool-safety.md). |
| `RISK_MODEL_NAME` | no | The model that rates commands. Empty means `MODEL_NAME`; a small, fast model is best. |
| `CONTEXT_WINDOW` | no | The model's context window in tokens, for auto-compact (default: what Pydantic AI knows about the model, else `128000`). [Details](docs/auto-compact.md). |
| `JAMMY_UPLOAD_LIMIT_MIB` | no | Largest attached file (default `512`). |
| `JAMMY_UPLOAD_KEEP_DAYS` | no | Days to keep an attached file no chat mentions (default `7`, `0` keeps them). |
| `SEARXNG_SECRET` | no | SearXNG's secret key. Empty makes a random one at each start, which is fine since only the workspace uses it. |
| `WORKSPACE_FIREWALL` | no | `on` (default) keeps the workspace off the Docker host and your LAN, apart from what `firewall/policy.conf` allows. `off` lets it reach them. [Details](docs/docker.md#workspace-firewall). |
| `PRIVACY_SHIELD` | no | `on` swaps private details for placeholders like `{{HOME_ADDRESS}}` before anything reaches the model provider. Default `off`. [Details](docs/privacy-shield.md). |
| `CAMOFOX_ACCESS_KEY` | for browser tools | A random key shared by the workspace and the Camofox container. |
| `JAMMY_UPDATER_URL`, `JAMMY_UPDATER_TOKEN` | no | Enable **Settings → App updates**. Set both or neither. |
| Provider keys such as `ANTHROPIC_API_KEY` | no | Any key that `litellm/config.yaml` names as `os.environ/...`. The `llm` container reads it straight from `.env`. |
| `JAMMY_TAG` | no | Image tag to pull: `latest` (default), a commit, a release, or `pr-<number>`. |

Never commit `.env`. The full set of paths, volumes and limits is in [docs/docker.md](docs/docker.md).

## Optional extras

**Browser tools.** Add the Camofox container and set `CAMOFOX_ACCESS_KEY` in `.env`:

```dotenv
COMPOSE_FILE=docker-compose.yml:docker-compose.camofox.yml
```

With the overlay named in `.env`, a plain `docker compose up -d` (and the updater) always includes it.

Each chat gets its own browser session. See [Browser tools](docs/docker.md#browser-tools).

**Shell safety.** Pick **Auto**, **Approval** or **Off** under **Shell safety** in the model menu, or set the default with `SHELL_RISK` in `.env`. See [tool-safety.md](docs/tool-safety.md).

**Privacy shield.** Set `PRIVACY_SHIELD=on` and, for names and addresses as well as fixed formats, add OpenAI's Privacy Filter running locally by naming its overlay in `.env` (join several overlays with `:`), then `docker compose up -d`:

```dotenv
COMPOSE_FILE=docker-compose.yml:docker-compose.privacy.yml
```

Private details reach the cloud model as placeholders such as `{{HOME_ADDRESS}}` and are put back on your side. Teach it details in **Settings → Privacy shield**; new ones it spots in a message wait for your **Hide it** or **Send as is**. See [privacy-shield.md](docs/privacy-shield.md).

**Generated files.** Files the agent writes to `/files` appear under the reply with downloads and previews. [Set up the shared output folder](docs/docker.md#generated-files).

## Develop

Rust server and Python sidecar tests, the same ones CI runs:

```sh
cd server && cargo test && cargo clippy --all-targets -- -D warnings
cd workspace && pip install -r requirements.txt && python3 -B -m unittest discover -s tests -t .
```

To look at the page without Docker:

```sh
cd server && JAMMY_WEB=../web JAMMY_DATA_DIR=/tmp/jammy-data JAMMY_AUTH=off cargo run    # then open http://localhost:8080
```

With no `WORKSPACE_URL`, replies end with a "no backend" error. Point it at a mock sidecar to try streaming. CI builds all four images and, for pushes to `main` and same-repository pull requests, publishes them.

Coding agents: start with [AGENTS.md](AGENTS.md). The roadmap is [docs/PARITY.md](docs/PARITY.md): a checklist of self-contained items, each with a **Done when**.

## Documentation

| | |
| --- | --- |
| [docs/docker.md](docs/docker.md) | Containers, volumes, choosing a model endpoint, browser tools, files, security, and what the server does |
| [docs/events.md](docs/events.md) | The reply event format, approvals, background jobs and the scheduled-jobs API |
| [docs/tool-safety.md](docs/tool-safety.md) | The shell risk classifier and approval cards |
| [docs/privacy-shield.md](docs/privacy-shield.md) | The privacy shield: placeholders for private details, its cards and the local detector |
| [docs/auto-compact.md](docs/auto-compact.md) | How long chats are shortened before they reach the model |
| [docs/PARITY.md](docs/PARITY.md) | The roadmap: what's built, what's next, ground rules |
| [AGENTS.md](AGENTS.md) | Notes for coding agents working in this repo |
