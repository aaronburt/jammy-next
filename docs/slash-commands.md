# Slash commands

Type `/` at the start of a message to open the command list. It filters as you type; Up/Down move, Enter or Tab
picks and Escape closes. `/model`, `/effort` and `/mode` then list their values. A message that starts with a slash
but isn't a command (such as `/etc/hosts`) is sent as typed.

| Command | What it does | Runs in |
| --- | --- | --- |
| `/new` | Start a new chat | page, Discord |
| `/retry` | Write the last reply again | page |
| `/compact` | Summarise the chat and carry on in a fresh one (Chat tools → Start fresh with a summary) | page |
| `/clear` | Clear the chat's messages, with Undo for 15 seconds | page |
| `/model <name>` | Pick the model by full name, short name or a unique part of one; `auto` goes back to the default | page |
| `/effort <auto\|low\|medium\|high>` | Set the reasoning effort | page |
| `/why` | Why the last reply used its model and effort (the panel under its model label) | page, Discord |
| `/mode <auto\|approval\|off>` | Set the shell safety mode | page |
| `/jobs` | Open Scheduled jobs (Discord: the agent lists them) | page, agent |
| `/files` | Open Uploaded files | page |
| `/remember <text>`, `/forget <which>`, `/memories` | Save, delete or list memories | agent |
| `/schedule "<when>" <prompt>` | Create a scheduled job | agent |
| `/search <query>` | Web search only | agent |
| `/read <url>` | Read a page and summarise it | agent |
| `/sh <command>` | Run the command as typed | agent |
| `/help` | List the commands | Discord |

The page's commands live in `web/assets/js/commands.js`. The agent's commands are stored in the chat as typed; when
the server builds the model request it swaps each for an instruction (`server/src/commands.rs`), so they mean the
same from the page, Discord and a job's prompt. The agent then calls its usual tools, so `/sh` goes through the shell
safety mode, and on Discord memory and job tools still need a trusted user's approval. Discord answers the page-only
commands with a note that they work in the page only.
