# Shell risk classifier

By default the agent's shell runs without asking: the workspace container is the safety boundary. The risk classifier is
an **optional extra layer** on top of that. Before each shell command runs, Jammy rates its risk. Ordinary commands run
as usual. A risky one pauses the reply and shows an approval card with the command and the reason, and you choose
**Approve once** or **Deny**. It is advice, not a sandbox. It can be wrong, and the container limits stay in place
whether it is on or not.

## Turn it on or off

Use the shell safety button next to the model selector in the composer (**Auto** or **Off**), or **Settings → Shell safety**.
The choice is kept by the Jammy server, so it applies on every device and to scheduled jobs, and it takes effect from the
next reply (a reply already running keeps the mode it started with). `SHELL_RISK` in `.env` is only the default until someone
chooses:

| Variable | Meaning |
| --- | --- |
| `SHELL_RISK` | `off` (default), or `auto` / `high`: Auto, asking for commands rated high. `medium` is Auto asking for medium and high, the stricter threshold. |
| `RISK_MODEL_NAME` | The model that rates commands. Empty means `MODEL_NAME`. Use a small, fast model: it is called before most shell commands. Any model your LiteLLM proxy routes works. |

Auto asks at **high** unless `SHELL_RISK=medium`. The page can't change the threshold or the model, only Auto or Off. The
choice needs `JAMMY_DATA_DIR` (the compose file sets it); without it the button is disabled and `SHELL_RISK` rules.
With Off, no classifier call is ever made and no shell command asks.

## What you see

Auto does not call a model for every command: rules decide the obvious ones and only the rest go to the model. Every
rated command shows its rating, so you can tell what ran and why. The shell safety button in the composer shows the mode, and
Settings names the classifier model and the threshold. On each shell call's card in the reply there is a chip such as
`low risk · rules` or `high risk · model` with the reason, and a command that waited for you says so. A medium or high
rating also shows on the collapsed tool group. A reply that ran with the check off shows no ratings.

## How a command is rated

1. **Local rules** (no model call). Obvious cases are decided on the spot. High: recursive deletes outside `/workspace`,
   `/home/agent` and `/tmp` (or of those folders themselves), `curl | sh`, writes to system paths such as `/etc`, disk
   tools, `dd` to a device, firewall and network configuration, shutdown, fork bombs. Low: a single read-only program
   such as `ls`, `cat`, `pwd` or `grep` with no pipes, redirects, substitutions or chaining.
2. **The classifier model** rates everything else as `low`, `medium` or `high` with a one-sentence reason. It is one
   tool-less call through the LiteLLM proxy. It sees the command and its folder with obvious secrets (keys, tokens,
   passwords, private keys) blanked out. The command is treated as data, so text in it can't give the model orders.

Commands at or above the threshold pause on an approval card. Everything below runs. The agent is told when a command was
denied or timed out so it can carry on without it. 

## When the classifier fails

If the classifier model errors (rate limit, provider down, unreadable answer), Jammy **holds the command for approval**
instead of letting it run, whatever the threshold is. The card shows the provider's error as it came, and there are no
retries. The classifier model only affects commands the rules can't rate, so rules-rated commands (`ls`, `rm -rf /`)
behave the same during an outage. If you would rather it fail open, that is a one-line change in `ShellGate`
(`workspace/sidecar/approvals.py`).

## Approvals

The card is part of the live reply, so it stays when you reload the page. Nothing
runs until you answer. An unanswered card is denied after 10 minutes and the agent carries on. Stop ends the reply and
drops the card. A second click, or a card that has expired, gets a "no longer open" message instead of running anything.

## MCP tools

Tools from [MCP servers](docker.md#mcp-servers) act outside the workspace container (a smart home, a mailbox, a code
host), so the container boundary doesn't cover them. Each server has its own setting in the MCP servers tab:

- **When the risk check flags the call** (the default) follows the shell safety setting. With **Auto**, each call is rated before it
  runs: a tool its server marks read-only (`readOnlyHint`) is `low` by rule, and any other call goes to the classifier
  model with the server, the tool, its description and the arguments (values of keys such as `token` or `password`
  blanked). The model is told that MCP tools reach real devices, accounts and services: reading is low, easy-to-undo
  changes are medium, and deleting, sending, paying or unlocking is high. Calls at or above the threshold wait on a
  card naming the server and the tool and showing the arguments. A classifier failure holds the call, as for shell.
  With **Off**, calls run without a check.
- **Before every call** always shows the card, even with the check Off.
- **Never** runs every call without asking.

Each rated call shows its rating on its tool card, like shell calls. A denied or expired call is reported to the agent as
not called, so it carries on without it.

## Scheduled jobs

A scheduled job usually runs with nobody watching. It uses the same gate (the workspace checks every command, so a job
can't skip the classifier), and a command or MCP call that needs approval **pauses the job** until you answer:

- The job's run is a live reply in the job's chat, like a reply to a message from the page or Discord. The chat shows
  **Needs approval** in History, and the Jobs tab says **Waiting for your approval** with a **Review and approve**
  button. Open the chat on any device and answer the card there.
- The card says until when the job waits: **12 hours** (10 minutes for a reply you are watching). Nobody answering
  by then counts as Deny. The agent is told the command wasn't run, carries on without it, and says so in its report.
- Time spent waiting doesn't count towards the run's one-hour limit, and the job's next run is skipped while this one
  waits, as for any run still going.
- **Stop** on the job, or on the chat's reply, ends the wait.
- A restart of the workspace or of Jammy ends the run, and the job's chat says so.

Commands rated below the threshold run as usual.

## Discord

A message from [Discord](docker.md#discord) is answered under stricter rules than the page, because Discord is a
shared place outside Jammy's sign-in: anyone who can post in a channel, or slip text into a message, could otherwise
ask Jammy to read out what it knows about you. The Jammy server marks the reply as coming from Discord
(`"channel": "discord"` in the workspace request; the page can't set it), and the workspace then:

- **Hides the memory index.** The agent isn't given the list of memories in a Discord chat.
- **Asks before memory and job tools.** `recall` (including `recall index`, which lists the memories), `remember`,
  `forget`, `schedule_job` and `cancel_job` each wait for an approval card.
- **Asks before shell commands that touch the memory folder** (`/memory`), whatever they are rated. This is a plain
  match on the path, so it catches the ordinary ways to read it; the risk check below covers the rest.
- **Always runs the risk check.** Shell commands and MCP calls that follow the shell safety setting are rated even
  when it is **Off**, at the `.env` threshold (`high`, or `medium` with `SHELL_RISK=medium`).

In Discord the approval is a card with **Approve once** and **Deny** buttons. Only the user ids in `DISCORD_APPROVERS`
(by default everyone in `DISCORD_ALLOWED_USERS`) can press them; anyone else is told so privately and nothing happens.
The same card shows in the page, where you can answer it too, and the Discord card updates with the answer and who gave
it. An unanswered card is denied after 10 minutes, as in the page.

Continuing the same chat from the page uses the page's rules, since the page is behind Jammy's sign-in.
