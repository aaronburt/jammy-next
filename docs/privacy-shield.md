# Privacy shield

Off by default. With `PRIVACY_SHIELD=on` in `.env`, private details are swapped for placeholders such as
`{{HOME_ADDRESS}}` or `{{PERSON_A}}` in everything Jammy sends to the model provider, and swapped back on your side:
in the reply you read, in its reasoning, and in tool calls before they run. The cloud model works with the placeholders
and never sees the real values.

```text
you ──► "Send the parcel to 12 Rose Lane, Leeds"
                │  workspace: swap known details, ask about new ones
                ▼
cloud model ◄── "Send the parcel to {{HOME_ADDRESS}}"
cloud model ──► shell: echo "{{HOME_ADDRESS}}" > label.txt
                │  workspace: swap back before the tool runs and before you see it
                ▼
shell runs echo "12 Rose Lane, Leeds" > label.txt
```

## Turning it on

1. Set `PRIVACY_SHIELD=on` in `.env` and run `docker compose up -d`. Settings now has a **Privacy shield** section.
2. Optional but recommended: add the local detector, which spots names, addresses, dates and other details that have
   no fixed format:

   ```sh
   docker compose -f docker-compose.yml -f docker-compose.privacy.yml up -d
   ```

   It adds the `privacy` container: [OpenAI's Privacy Filter](https://github.com/openai/privacy-filter) (Apache 2.0, a
   1.5B-parameter token classifier with 50M active parameters) running on CPU behind a small HTTP API
   (`privacy/server.py`). The first start downloads the model, about 3 GB, into the `privacy-model` volume; Settings
   says when it is ready. It is limited to 6 GB of memory; `PRIVACY_THREADS` caps its CPU threads. Combine it with the
   other overlays (`-f docker-compose.camofox.yml`) as usual, and build it from source with
   `-f docker-compose.privacy.build.yml`.

## What gets hidden

- **Details you teach it.** Settings → Privacy shield → *Teach it a private detail*: the detail and a placeholder name
  (`HOME_ADDRESS`; left empty it is `DETAIL`). You can rename a placeholder, remove a detail, or mark one as always
  allowed. Matching ignores case and spacing, and only whole words count, so `Al` doesn't hide part of `Alps`.
- **Details it spots in your new messages.** Before a reply starts, your newest message is checked by rules for fixed
  formats (email addresses, phone numbers, card numbers that pass the Luhn check, IBANs, UK postcodes, National
  Insurance numbers, sort codes) and by the local detector when it is running. Each detail it doesn't know yet is put
  to you on a card before anything is sent: **Hide it** or **Send as is**. Jammy remembers either answer, so it asks
  once per detail. A detail that is part of one already hidden (`Leeds` inside a hidden address) isn't asked about.
- **Without anyone watching**, in scheduled jobs and Discord, or when a card isn't answered within 10 minutes, a new
  detail is hidden for that chat only. Settings lists those as "only in …", with **Hide everywhere** to keep them.

Placeholders are named after the kind of detail and lettered in order: `PERSON_A`, `PERSON_B`, `EMAIL_A`. The reply
footer shows how many details were hidden in the message it answers (hover for the placeholders).

## What is covered

The swap happens on the HTTP connection from the workspace to the LiteLLM proxy (`ShieldTransport` in
`workspace/sidecar/privacy.py`), so it covers every model call made while serving a request, whatever it is for:
the agent and its tools' arguments and results, the auto router, the shell risk check, auto-compact, background shell
job updates, the auto-memory digest, and `/complete` (greetings, follow-up suggestions, summaries). Streamed replies
are restored as they arrive; text that might be the start of a placeholder waits for the next chunk.

The list lives in the Jammy server's database (`privacy_facts`), not in the workspace, so the agent's shell can't read
or change it. The server adds it to each request; the workspace keeps it in memory for that request only. The local
detector is called directly from the workspace, not through LiteLLM: it is a local tagger, not a chat model, and what
it reads must not leave the host. It is the one model call that doesn't go through the proxy.

## What it doesn't do

- **Tools get the real values.** That is the point of swapping back, but it means a `web_search` or `read_page` with
  your address in it sends the address to SearXNG and the sites it reaches, and an MCP tool sends it to that server.
- **Only your newest message is screened.** Earlier messages, attachments' contents, tool output and web pages are
  covered by the details you taught it, not by the rules or the detector. If you turn the shield on mid-chat, earlier
  messages aren't screened.
- **A detector that isn't ready doesn't stop the reply.** If the `privacy` container is still downloading or can't be
  reached, the rules and your saved details still apply, and the reply footer says the detector couldn't check that
  message.
- **The model can still infer.** A placeholder hides the value, not the fact that there is one, and the surrounding
  text can give a lot away.
- **Images aren't checked.** Pictures and other files are sent as they are.

The shield works alongside [auto model routing](docker.md#auto-model-routing): the router sees the placeholders too, so
a chat that is only private because of hidden details may no longer go to the `private` route. Keep that route for
chats that are sensitive as a whole.
