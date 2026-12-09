# Jammy

A chat window with a jam-jar personality. One small Rust (Rocket) container serves the page and keeps live replies, so replies survive a closed tab.

**Status: there is no model backend yet.** Chat shows "No backend is configured yet" until one is connected. This repo is a separate project from [Jammy](https://github.com/aaronburt/jammy) and has no Hermes in it; the plan is a Pydantic AI workspace container (an Ubuntu box with a shell) behind the server, with memory and scheduled jobs.

- `web/` is the UI: `index.html`, a stylesheet, and plain ES modules in `web/assets/js/` with no build step. marked, DOMPurify and the fonts are bundled in `web/assets/`, so the page makes no third-party requests.
- `server/` is the Rocket server. It serves the page, keeps live replies, hands chats between devices and serves generated files. Jammy always runs behind this server; the page can't be opened on its own.
- **History** lists the chats saved in this browser and shows which replies are running or new. Pin chats to keep them at the top. Search a chat by message text and open a matching snippet to jump to it.
- **Chat links** use the chat ID in the address bar (`#chat=<id>`). Copy the URL to reopen a chat saved in this browser, or open Jammy without the ID to start a fresh conversation. An unsent draft from the new-chat screen is saved as a chat in History when you reopen the bare URL.
- **Chats** are saved in this browser's IndexedDB, with attachments alongside them. Jammy shows a warning if the browser refuses to save, and removes stored attachments once no chat or draft uses them.
- **Live replies** can run in separate chats at the same time, with Stop scoped to the open chat. Replies keep running on the Jammy server if the browser disconnects and catch up when it returns or reloads.
- **Drafts** keep unsent text and attachments in their own chat in this browser. Scroll up while a reply is arriving and use **Jump to latest** when you're ready to return to it.
- **Continue on another device** creates a link in the chat header. Open it on your other device within 10 minutes to pick up the chat, its attached files, and any live reply. Each link can be claimed by one browser.
- **Branch here** opens a separate chat with the conversation up to the selected message, including attachments.
- **File attachments** accept UTF-8 text files and PNG, JPEG, WebP, or GIF images. Use the paperclip, paste a screenshot, or drop files on the composer.
- **Generated files** appear below the reply, with downloads and previews for PDF, common images, and text files. [Set up the shared output folder](docs/docker.md#generated-files).
- **Question cards** appear when Jammy offers distinct choices. Tap an option, including its recommendation when available, or write your own reply. If you already have a draft or attachments, tapping an answer adds the choice to your draft for review.
- **Chat tools** include saved tasks, a preview of the next message's attachments, and an editable summary for starting a fresh chat. Saved tasks keep a prompt and thinking level in the browser.
- **Reply actions** let you download replies as Markdown, save individual code blocks, or quote selected text into the composer.
- **@ in the message box** attaches an earlier chat to the message. It goes in front of the message as a transcript (capped at about 12,000 characters).
- `Dockerfile` and the compose files run it. See [docs/docker.md](docs/docker.md).

## Run it

```sh
git clone https://github.com/aaronburt/jammy-next && cd jammy-next
cp .env.example .env     # nothing in it is required yet
docker compose up -d
```

Open http://localhost:8080.

This pulls `ghcr.io/aaronburt/jammy-next:latest`. To build locally instead:

```sh
docker compose -f docker-compose.yml -f docker-compose.build.yml up -d --build
```

To update: `docker compose pull && docker compose up -d`.

The first time, GitHub keeps a new package private: on github.com open your profile > Packages > jammy-next > Package settings and set visibility to Public (or `docker login ghcr.io` first).

## Prebuilt image

Every push to `main` builds the image in GitHub Actions and publishes it to
`ghcr.io/aaronburt/jammy-next` (`latest`, plus a tag per commit and per `v*` release).
To use it instead of building locally:

```sh
docker run -d -p 127.0.0.1:8080:8080 --env-file .env ghcr.io/aaronburt/jammy-next:latest
```

Never commit `.env`.

## Tests

```sh
cd server && cargo test && cargo clippy --all-targets -- -D warnings
```
