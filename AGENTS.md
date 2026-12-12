# Notes for coding agents

jammy-next is a self-hosted chat app with an agent behind it: a Rust (Rocket) server and a plain-JS page in the `jammy`
container, a Pydantic AI agent with a real shell in the Ubuntu `workspace` container, and a LiteLLM proxy (`llm`) in
front of any model provider. See `README.md` and `docs/docker.md`.

## What to work on

The roadmap is [docs/PARITY.md](docs/PARITY.md): a checklist of self-contained items that bring jammy-next up to what
the original Jammy did on Hermes. Unless you were given a specific task, take the first unticked item whose
dependencies are ticked, follow its **Done when**, and tick it in the same pull request.

## Rules

Follow the [ground rules in docs/PARITY.md](docs/PARITY.md#ground-rules). The short version: no Hermes; keep it
streamlined; every model call goes through the LiteLLM proxy; show provider errors as they come with no retries; the
workspace container is the safety boundary; the page has no build step, a strict CSP and no third-party URLs; settings
and secrets live in `.env`, which `jammy` and `llm` read whole while the workspace gets only the variables it needs.

[aaronburt/jammy](https://github.com/aaronburt/jammy) is the original Hermes-based app. Read it for reference; never
change it from this repo's work.

## Layout

- `server/src/`: `main.rs` (routes, page config block, CSP), `auth.rs` (sign-in: a request fairing, sessions, login page), `replies.rs` (live replies), `request.rs` (builds the model request from a stored chat, and the persona setting), `workspace.rs` (calls to
  the sidecar), `chats.rs` (stored chats and small attachments), `outputs.rs` (generated files), `uploads.rs` (large and binary attachments, the Files tab's API and their sweep), `jobs.rs` (scheduled jobs:
  scheduler, runs, API), `mcp.rs` (MCP server list and API), `secrets.rs` (saved secrets, trusted scripts, and runs in the runner container with server-checked approval), `memory.rs` (the Memory tab's API and the digester that auto-saves memories from quiet chats), `routing.rs` (the log and stats of route decisions and effort raises), `commands.rs` (the agent's slash commands, expanded into the model request), `discord.rs` (the Discord bot), `store.rs` (SQLite and its migrations), `handoff.rs`, `updates.rs`.
- `web/`: `index.html`, `login.html` and `assets/` (`jammy.css`, ES modules in `js/` with `sync.js` keeping chats in step with the server and `commands.js` the `/` command popup, vendored libraries and fonts).
- `workspace/`: `Dockerfile`, `entrypoint.sh`, `sidecar/` (`server.py` HTTP side, `agent.py` agent and event stream,
  `shell.py`, `memory.py`, `digest.py` (reads a quiet chat and saves what is worth keeping), `jobs.py` for the scheduling tools, `risk.py` and `approvals.py` for the shell risk classifier, `router.py` for auto model routing and upward-only rerouting, `effort.py` for the agent's `raise_effort` tool,
  `browser.py` for the optional Camofox tools and the monitor that notices Camofox restarts, `mcp.py` for user-added MCP servers, `secrets.py` for the `run_with_secrets` tool and its leak check, `runner.py` for the `runner` container that runs those scripts, `compaction.py` for auto-compact, `packages.py` with the `bin/jammy-packages` apt/pip wrapper for reinstalling packages on rebuild, `firewall.py` for the
  `firewall` container that owns the workspace's network and its outbound rules) and `tests/`.
- `browser/`: the Camofox image, with `watchdog.mjs` (restarts it when it hangs) and `plugins/jammy` (`/jammy/status`).
- `litellm/config.yaml`: the proxy's routes; `litellm/workspace_auth.py`: its keys (the workspace's key may only list
  and call models). `firewall/policy.conf`: what the workspace may reach on the host and LAN. `scripts/jammy-updater.py`: the host-side updater.

## Checks

```sh
cd server && cargo test && cargo clippy --all-targets -- -D warnings
cd workspace && pip install -r requirements.txt && python3 -B -m unittest discover -s tests -t .
```

To look at the page without Docker: `cd server && JAMMY_WEB=../web JAMMY_DATA_DIR=/tmp/jammy-data JAMMY_AUTH=off cargo run`, then open http://localhost:8080.
Without `WORKSPACE_URL` replies end with a "no backend" error; point it at a mock sidecar to test streaming.
CI (`.github/workflows/docker.yml`) runs the same checks and builds both images.
