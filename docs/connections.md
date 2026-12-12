# API connections

An API connection lets the agent call an HTTP API, such as Home Assistant, without ever seeing its address or its
secrets. Add one in the **Connections** tab (the plug in the sidebar), under **API connections**.

## Why not just give the agent the token

The workspace's shell runs with `sudo`, so anything the workspace container is given can be read by the agent: its
environment, files, the body of a reply, and the memory of the sidecar process. That includes the headers of an
[MCP server](docker.md#mcp-servers), which are sent to the workspace so it can connect. A connection is different: its
base URL and secret headers stay in the `jammy` server's database and never reach the workspace or the page.

## How a call works

1. Each reply gets the enabled connections' names, notes and rules (methods, paths, when to ask), and nothing else.
2. The agent calls `call_connection` with a connection, a method, a path such as `/api/states`, and an optional body.
3. The sidecar asks the `jammy` server (`POST /internal/connections/<name>/request`, with `WORKSPACE_TOKEN`).
4. The server checks the method and path against the connection's lists, adds the base URL and secret headers, and
   sends the request. It follows no redirects, gives up after 30 s and keeps at most 256 KB of the answer.
5. Before the answer goes back, every secret header value (and the token on its own, for `Bearer <token>`), the base
   URL, and its host with and without the port are replaced with `[hidden]`. Error messages are cleaned the same way.

Because the `jammy` container makes the call, the address must work from there. Unlike the workspace, `jammy` is not
behind the [workspace firewall](docker.md#workspace-firewall), so a LAN address such as `http://192.168.1.20:8123`
works without a `policy.conf` line, and the agent still can't reach that address itself.

## What the agent may call

- **Methods**: tick the ones it may use. GET only is read-only for most APIs.
- **Paths**: one prefix per line. `/api/` allows `/api/states` and anything under it; `/api` also allows `/api` itself;
  `/` allows everything. Paths with `..`, `//`, backslashes or encoded dots and slashes are refused, so a call can't
  step outside a prefix.
- **Ask before a call**: **before anything but a read** (the default: GET and HEAD run, anything else waits for your
  **Approve once / Deny** card), **before every call**, or **never**. A chat from Discord asks before every call.

The server enforces all three itself. For a call that needs approval, it remembers each approval card the workspace
sends and each answer you give, and makes the call only with the id of a card you approved for exactly that method,
path and body, once, within 15 minutes. So even a shell that skips the sidecar and calls the server with
`WORKSPACE_TOKEN` can't make a write you didn't approve, or a call outside the lists.

## Changing a connection

The page never sees the URL or the header values again. Leave a header value blank to keep it. Typing a new URL needs
every header value typed again, so a saved token can't be sent to a new address unless you enter it. **Test** sends a
GET to the first allowed path with the saved secrets and shows the status code.

## Limits

- Hiding works on exact matches. A service that echoes a secret encoded (base64, percent-encoded) would get it past
  the filter; Home Assistant's REST API doesn't echo its token.
- What an approved call does is up to the API: approving `POST /api/services/shell_command/...` lets Home Assistant
  run that command.
- With `JAMMY_AUTH=off` (or header auth that the workspace can satisfy) the workspace can reach the page's API, so it
  could loosen a connection's rules or answer its own cards. It still can't read the URL or the secrets. Keep sign-in
  on (the default) if that matters.
- Self-signed HTTPS certificates are refused; use `http://` on your LAN or a proper certificate.

## Home Assistant

1. In Home Assistant, open your profile, **Security**, and create a **long-lived access token**.
2. Add a connection named `Home Assistant`, base URL `http://<its LAN IP>:8123`, header `Authorization` with value
   `Bearer <token>`, methods GET and POST, path `/api/`.
3. A note helps the agent: "GET /api/states lists entities; POST /api/services/<domain>/<service> with
   {"entity_id": "light.kitchen"} switches things."
