# Jammy

A chat window with a jam-jar personality. One small Rust (Rocket) container serves the page and keeps live replies, so replies survive a closed tab.

**Status: first backend milestone.** The agent can run shell commands in an Ubuntu workspace container and keeps memories across chats, on any model endpoint you point the LiteLLM proxy at. Scheduled jobs (cron) run unattended and keep their last results. Not built yet: Discord, compaction, MCP tool approvals. What's left before it matches the original Jammy is tracked in [docs/PARITY.md](docs/PARITY.md). This repo is a separate project from [Jammy](https://github.com/aaronburt/jammy) and has no Hermes in it.

- `web/` is the UI: `index.html`, a stylesheet, and plain ES modules in `web/assets/js/` with no build step. marked, DOMPurify and the fonts are bundled in `web/assets/`, so the page makes no third-party requests.
- `server/` is the Rocket server. It serves the page, keeps live replies (relaying the workspace agent's stream), hands chats between devices and serves generated files.
- `workspace/` is the Ubuntu workspace image: a Pydantic AI agent with a bash tool (`agent` has sudo) and file-based memory. `litellm/` configures the LLM proxy it talks to. Jammy always runs behind this server; the page can't be opened on its own.
- **History** lists the chats saved in this browser and shows which replies are running or new. Pin chats to keep them at the top. Search a chat by message text and open a matching snippet to jump to it.
- **Chat links** use the chat ID in the address bar (`#chat=<id>`). Copy the URL to reopen a chat saved in this browser, or open Jammy without the ID to start a fresh conversation. An unsent draft from the new-chat screen is saved as a chat in History when you reopen the bare URL.
- **Chats** are saved in this browser's IndexedDB, with attachments alongside them. Jammy shows a warning if the browser refuses to save, and removes stored attachments once no chat or draft uses them.
- **Live replies** can run in separate chats at the same time, with Stop scoped to the open chat. Replies keep running on the Jammy server if the browser disconnects and catch up when it returns or reloads.
- **Background commands** let long shell commands run while you keep chatting. Open **Command logs** to follow the output, or use **Cancel job** to stop the command. Jammy posts an update in the job card when the command finishes.
- **Drafts** keep unsent text and attachments in their own chat in this browser. Scroll up while a reply is arriving and use **Jump to latest** when you're ready to return to it.
- **Continue on another device** creates a link in the chat header. Open it on your other device within 10 minutes to pick up the chat, its attached files, and any live reply. Each link can be claimed by one browser.
- **Branch here** opens a separate chat with the conversation up to the selected message, including attachments.
- **File attachments** accept UTF-8 text files and PNG, JPEG, WebP, or GIF images. Use the paperclip, paste a screenshot, or drop files on the composer.
- **Generated files** appear below the reply, with downloads and previews for PDF, common images, and text files. [Set up the shared output folder](docs/docker.md#generated-files).
- **Shell approvals** are optional. With `SHELL_RISK` set, a second model rates each shell command and risky ones wait for your **Approve once** or **Deny** in the reply. [How it works](docs/tool-safety.md).
- **Browser tools** are available with the optional Camofox container. Jammy can read public pages, follow links, and attach screenshots when asked. [Enable Camofox](docs/docker.md#browser-tools).
- **Question cards** appear when Jammy offers distinct choices. Tap an option, including its recommendation when available, or write your own reply. If you already have a draft or attachments, tapping an answer adds the choice to your draft for review.
- **Chat tools** include saved tasks, a preview of the next message's attachments, and an editable summary for starting a fresh chat. Saved tasks keep a prompt and thinking level in the browser.
- **Scheduled jobs** run a prompt on a cron schedule with nobody watching (Chat tools → Scheduled jobs, or ask the agent: "every weekday at 9, check the backups"). The server keeps each job's last runs; **Open result** turns one into a chat. See [docs/events.md](docs/events.md#scheduled-jobs).
- **Reply actions** let you download replies as Markdown, save individual code blocks, or quote selected text into the composer.
- **@ in the message box** attaches an earlier chat to the message. It goes in front of the message as a transcript (capped at about 12,000 characters).
- `Dockerfile` and the compose files run it. See [docs/docker.md](docs/docker.md).

## Run it

```sh
git clone --branch main https://github.com/aaronburt/jammy-next && cd jammy-next
cp .env.example .env     # fill in the model endpoint and two secrets
docker compose up -d
```

Open http://localhost:8080.

This starts three containers (the page, the workspace, the LLM proxy); see [docs/docker.md](docs/docker.md). To build locally instead:

```sh
docker compose -f docker-compose.yml -f docker-compose.build.yml up -d --build
```

To update: `docker compose pull && docker compose up -d`.
Jammy and the workspace use the same [reply event format](docs/events.md), so update both containers together.

For OpenCode Go, see the [endpoint and model settings](docs/docker.md#choose-the-model-endpoint).

The first time, GitHub keeps a new package private: on github.com open your profile > Packages > jammy-next > Package settings and set visibility to Public (or `docker login ghcr.io` first).

## Prebuilt image

GitHub Actions builds and publishes the images to `ghcr.io/aaronburt/jammy-next` and
`ghcr.io/aaronburt/jammy-next-workspace`, plus `-workspace-camofox` and `-camofox` for the optional
[browser tools](docs/docker.md#browser-tools). Every push to `main` publishes `latest` and a tag per commit, a `v*`
release publishes its version, and a pull request from this repository publishes `pr-<number>`. `docker-compose.yml`
uses them. To try a pull request without building anything:

```sh
JAMMY_TAG=pr-10 docker compose pull && JAMMY_TAG=pr-10 docker compose up -d
```

Never commit `.env`.

## Tests

```sh
cd server && cargo test && cargo clippy --all-targets -- -D warnings
cd workspace && pip install -r requirements.txt && python3 -B -m unittest discover -s tests -t .
```

Coding agents: start with [AGENTS.md](AGENTS.md).
