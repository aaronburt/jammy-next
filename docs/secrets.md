# Secrets

Secrets let the agent's scripts use keys and addresses, such as a Home Assistant URL and token, without the agent ever
seeing them. Save them in the **Connections** tab (the plug in the sidebar), under **Secrets**.

## Why the workspace can't hold them

The workspace's shell runs with `sudo`, so anything the workspace container is given can be read by the agent: its
environment, its files, the body of a reply and the memory of the sidecar process. That includes the headers of an
[MCP server](docker.md#mcp-servers), which are sent to the workspace so it can connect. Secrets never go there. Their
values stay in the `jammy` server's database, and the page and the workspace only ever see their names and notes.

## How a run works

1. Each reply gets the secrets' names and notes, and the scripts you trust.
2. The agent writes a bash script that uses them as environment variables, such as `"$HA_TOKEN"`, and calls
   `run_with_secrets` with the script, the names it needs and a short name for what it does.
3. The sidecar sends that to the `jammy` server (`POST /internal/secrets/run`, with `WORKSPACE_TOKEN`).
4. If you trust that exact script with those secrets, it runs. Otherwise the server refuses, and the sidecar:
   - has the **leak check** read the script first. Rules catch plain dumps (`env`, `printenv`, `set -x`,
     `/proc/*/environ`, `echo "$HA_TOKEN"`), and then the classifier model (`RISK_MODEL_NAME`, through LiteLLM) is
     asked whether the script could put a secret in its output or send it anywhere but the service it is for. A
     script it flags is blocked without asking you, and the agent is told why. It sees the script and the names,
     never a value.
   - shows you a card with the script, the secrets it uses and the leak check's verdict as a light: green (no leak
     found) or amber (the model isn't sure, or the check couldn't run), with a few words of why. Red scripts are
     blocked before they get a card. The buttons are **Run once**, **Always allow** (this exact script) and **Deny**.
5. The server makes the run only with the id of a card you approved for exactly that script and those secrets
   (once, within 15 minutes), or for a script you trust. It saw the card go out in the reply and your answer come
   back, so a shell that skips the sidecar and calls the server itself can't run anything you didn't approve.
6. The `runner` container runs the script: bash in a fresh empty folder, a plain environment plus the secrets, curl,
   jq and python3, none of the workspace's files, up to 60 seconds by default (600 at most), and at most 256 KB of
   output.
7. Before the output goes back, every secret's value is replaced with `[hidden]`, along with its base64, hex and
   URL-encoded forms, its long words or lines on their own (the token in `Bearer <token>`), and for a URL its host.
8. Files the script saved directly in `$OUT_DIR` (up to 10 files, 20 MB each, 25 MB in all) come back scrubbed the
   same way and are attached to the reply as downloads, so a camera snapshot never goes through the model. With
   `attach: false` they're saved under `/workspace/secret-runs/` for the agent to work on instead.

## What protects the values

- **Your approval** is the guarantee. The agent writes the script, so read what it does with each secret before you
  approve it. **Always allow** trusts that exact text with those secrets: any change, even a space, asks
  again. Trusted scripts are listed under **Secrets → Trusted scripts**, where **Stop trusting** removes one.
- **The leak check** is a filter in front of your approval, not a replacement. It runs in the workspace, where the
  agent's sudo shell could interfere with it, and a model can miss a leak that's well disguised (printing a token
  backwards or a few characters at a time). If it fails, the card says it couldn't check.
- **Scrubbing** catches the plain and common encoded forms in the output, not every transformation.

## Setting up the runner

The runner is the `runner` service in `docker-compose.yml`, built from the workspace image. It's on its own network
with `jammy`, so the workspace can't reach it, and it has a read-only filesystem, no capabilities and a small
`/tmp`. It can reach the internet and your LAN, like `jammy`, so a script can call Home Assistant on
`http://192.168.1.20:8123` without a `firewall/policy.conf` line.

1. Add a token to `.env`, which only `jammy` and the runner get:
   `RUNNER_TOKEN=` followed by the output of `python3 -c "import secrets; print(secrets.token_hex(32))"`.
2. Run `docker compose up -d`.

Without `RUNNER_TOKEN` the Secrets section says the runner isn't set up, and runs fail with that message.

## Home Assistant

1. In Home Assistant, open your profile, **Security**, and create a **long-lived access token**.
2. Add two secrets: `HA_URL` = `http://<its LAN IP>:8123` and `HA_TOKEN` = the token.
3. Ask Jammy to turn on a light. The script it writes should look like this:

   ```bash
   curl -s -X POST -H "Authorization: Bearer $HA_TOKEN" -H "Content-Type: application/json" \
     -d '{"entity_id": "light.kitchen"}' "$HA_URL/api/services/light/turn_on"
   ```

4. For a camera snapshot the script saves the image instead of printing it:

   ```bash
   curl -s -H "Authorization: Bearer $HA_TOKEN" "$HA_URL/api/camera_proxy/camera.front_door" -o "$OUT_DIR/front.jpg"
   ```

## Limits

- With `JAMMY_AUTH=off` (or header auth the workspace could satisfy) the workspace can reach the page's API, so it
  could answer its own cards. It still can't read a value. Keep sign-in on (the default) if that matters.
- Scripts running at the same time share the runner's user, so one could read another's environment. They're all
  scripts you approved.
- An approved script can reach the `jammy` server like any other host on its network.
