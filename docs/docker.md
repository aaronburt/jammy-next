# Jammy in Docker

One small container (a Rust Rocket server) that serves Jammy and keeps live replies. There is no model backend
yet: chat replies say "No backend is configured yet". The backend will be a separate workspace container.

```
browser ──► jammy container :8080 ──► /            Jammy page
                                  ├─► /api/reply   live replies (kept while the browser is away)
                                  ├─► /api/handoff continue a chat on another device
                                  └─► /api/outputs generated files
```

## Folder layout

```
jammy-next/
├── web/                      the page (the image copies it in at build time)
│   ├── index.html
│   └── assets/               jammy.css, js/ (ES modules, no build step), vendor/, fonts/
├── server/                   the Rocket server (Cargo.toml, Cargo.lock, src/)
├── Dockerfile                multi-stage: Rust build -> alpine runtime
├── docker-compose.yml        runs the published image
├── docker-compose.build.yml  builds the image from source instead
├── .env.example
├── docs/docker.md            this file
└── .github/workflows/docker.yml
```

## Run it

```sh
cd jammy-next
cp .env.example .env        # then edit .env
docker compose up -d
```

This pulls `ghcr.io/aaronburt/jammy-next:latest`. To build from source instead:

```sh
docker compose -f docker-compose.yml -f docker-compose.build.yml up -d --build
```

To update the published image: `docker compose pull && docker compose up -d`.

### Update from Settings

The published Compose deployment can update Jammy from **Settings → App updates**.
Run the updater on the Docker host from the directory where you run Compose.
It needs Python 3 and the same Docker access and Compose settings you use to deploy Jammy.

1. Generate a token with `python3 -c "import secrets; print(secrets.token_hex(32))"`.
2. Set `JAMMY_UPDATER_TOKEN` to that token in `.env` and set
   `JAMMY_UPDATER_URL=http://host.docker.internal:8765/update`.
3. Start the updater with `python3 scripts/jammy-updater.py --bind 172.17.0.1`.
   Use the Docker host address that `host.docker.internal` resolves to inside Jammy
   if it differs from `172.17.0.1`. Keep the updater running on the host.
4. Recreate Jammy once with `docker compose up -d` to apply the settings.
   If the deployment predates the button, pull the published image before this step.

**Update Jammy** pulls the published image and recreates the `jammy` service
only when the image changes. It waits for the replacement to become healthy
and tries to restore the previous image if startup fails. The button is available
to users who can access Jammy, so use your reverse proxy's login for shared deployments.

Open http://localhost:8080.

Settings come from `.env`, never the page. After editing `.env`, run
`docker compose up -d` to apply it. There are no required settings yet.

After changing anything in `web/`, rebuild with the two-file command above. To
work on the page without rebuilding, run the server from `server/` with
`JAMMY_WEB=../web cargo run` and reload the browser after each change.

Without compose:

```sh
cd jammy-next
docker build -t jammy .
docker run -d --name jammy -p 127.0.0.1:8080:8080 \
  --env-file .env jammy
```

## Generated files

Create a dedicated output folder that the workspace can write to and Jammy can read.
If they run on different hosts, mount the same shared folder on both. Set
`JAMMY_FILES_DIR` to the path Jammy sees and `JAMMY_WORKSPACE_FILES_DIR` to the
path the workspace's tools see. If the paths are the same, the second setting is
optional.

For example, a Compose override can mount an output folder read-only into Jammy.
Create `/srv/jammy-exports` and set permissions for the workspace user and the
Jammy container before starting it.

```yaml
services:
  jammy:
    environment:
      JAMMY_FILES_DIR: /exports
      JAMMY_WORKSPACE_FILES_DIR: /srv/jammy-exports
    volumes:
      - /srv/jammy-exports:/exports:ro
```

Finished files appear under the reply. Each reply
gets its own output subfolder. Downloads support up to 50 MiB per file and
20 files per reply. Text previews support up to 1 MiB, and PDF and common
image previews support up to 20 MiB. Files remain available while they stay
in the shared folder. Manage retention on the host that owns the folder.

## Security

Jammy has no login of its own. The compose file binds to `127.0.0.1` only. If you
open it to your network or put it behind a domain, add a login in front (your reverse
proxy's auth, Cloudflare Access, Tailscale, etc.). Once a backend runs tools, anyone who
can open the page can drive it.

## What the server does

- `GET /` serves the page with a small JSON config block filled in when the
  server starts (whether a backend is configured and whether app updates are
  enabled). It refuses to start if the page has no config block. `/assets/*`
  serves the page's scripts, styles and fonts.
- Every response carries a Content Security Policy that only allows the
  page's own scripts, styles and fonts, and connections back to this server.
- The Jammy page starts live replies through `/api/reply`. The server keeps each
  reply's event log while the browser is away and streams missed updates when
  it returns. Stop explicitly ends the reply. Active replies are capped at one
  hour. Completed replies are kept in memory for up to 30 minutes, with older
  replies evicted when the server reaches 32 buffered replies. A container
  restart clears the live buffer. With no backend, every reply ends with a
  "No backend is configured yet" error.
- **Continue on another device** uses the same Jammy address on both devices.
  Jammy holds a copy of the current chat and its attached files in memory for
  10 minutes, up to 16 MiB per link. The receiving browser saves the chat locally
  and reconnects to any live reply on the server. Generate a fresh link to hand
  off changes made after that transfer.
- The composer accepts up to four files per message and 8 MiB total. UTF-8 text
  files may be up to 64 KiB each. PNG, JPEG, WebP, and GIF images may be up to
  4 MiB each. Text files are sent as message context. Images need a backend and
  a model that accept image input.
- `GET /healthz` for the container health check.
