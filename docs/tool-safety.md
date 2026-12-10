# Shell risk classifier

By default the agent's shell runs without asking: the workspace container is the safety boundary. The risk classifier is
an **optional extra layer** on top of that. Before each shell command runs, Jammy rates its risk. Ordinary commands run
as usual. A risky one pauses the reply and shows an approval card with the command and the reason, and you choose
**Approve once** or **Deny**. It is advice, not a sandbox. It can be wrong, and the container limits stay in place
whether it is on or not.

## Turn it on

Set these in `.env` and apply with `docker compose up -d`:

| Variable | Meaning |
| --- | --- |
| `SHELL_RISK` | `off` (default), `high` (ask only for high risk) or `medium` (ask for medium and high). |
| `RISK_MODEL_NAME` | The model that rates commands. Empty means `MODEL_NAME`. Use a small, fast model: it is called before most shell commands. Any model your LiteLLM proxy routes works. |

With `SHELL_RISK=off` no classifier call is ever made and no shell command asks.

## How a command is rated

1. **Local rules** (no model call). Obvious cases are decided on the spot. High: recursive deletes outside `/workspace`,
   `/home/agent` and `/tmp` (or of those folders themselves), `curl | sh`, writes to system paths such as `/etc`, disk
   tools, `dd` to a device, firewall and network configuration, shutdown, fork bombs. Low: a single read-only program
   such as `ls`, `cat`, `pwd` or `grep` with no pipes, redirects, substitutions or chaining.
2. **The classifier model** rates everything else as `low`, `medium` or `high` with a one-sentence reason. It is one
   tool-less call through the LiteLLM proxy. It sees the command and its folder with obvious secrets (keys, tokens,
   passwords, private keys) blanked out. The command is treated as data, so text in it can't give the model orders.

Commands at or above `SHELL_RISK` pause on an approval card. Everything below runs. The agent is told when a command was
denied or timed out so it can carry on without it. Turning it on or off applies to the next reply.

## When the classifier fails

If the classifier model errors (rate limit, provider down, unreadable answer), Jammy **holds the command for approval**
instead of letting it run, whatever `SHELL_RISK` is. The card shows the provider's error as it came, and there are no
retries. The classifier model only affects commands the rules can't rate, so rules-rated commands (`ls`, `rm -rf /`)
behave the same during an outage. If you would rather it fail open, that is a one-line change in `ShellGate`
(`workspace/sidecar/approvals.py`).

## Approvals

The card is part of the live reply, so it stays when you reload the page. Nothing
runs until you answer. An unanswered card is denied after 10 minutes and the agent carries on. Stop ends the reply and
drops the card. A second click, or a card that has expired, gets a "no longer open" message instead of running anything.

## Scheduled jobs

A scheduled job runs with no page open, so there is nowhere to show a card. It uses the same gate (the workspace
checks every command, so a job can't skip the classifier), but a command that would need approval is **refused at once**
instead of waiting. The agent is told the command wasn't run and why, and carries on without it. Its report says what it
skipped. Commands rated below the threshold run as usual. A job that really needs a risky command has to run with
`SHELL_RISK=off`, or be rephrased so the command is ordinary.
