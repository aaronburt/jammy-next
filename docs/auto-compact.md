# Auto-compact

Long chats are shortened before they reach the model, so they don't run into its context window. Nothing is
summarised by another model call, and nothing is deleted: the chat in Jammy, and the agent's own history during a
reply, stay whole. Only the request sent to the model is shorter.

## How it works

Before each model request in a reply, the sidecar (`workspace/sidecar/compaction.py`) estimates the request's size:
the messages, the instructions and the tool definitions, at about four bytes a token and 1,000 tokens an image. When
that reaches **60%** of the context window, it sends:

- the last 20 messages (the *keep recent* setting) in full, together with every tool call and result between them;
- the 60 messages before those as excerpts that get shorter the older they are;
- for anything older, a short list of the sentences that look like decisions, errors and open questions;
- pinned messages word for word, if they were among the dropped ones.

The excerpts go in one note at the start of the request, marked as historical quotes, and the whole request is
aimed at 55% of the window. The cut is always at one of your messages, so a tool call is never separated from its
result. The sidecar logs a line such as `auto-compact sent 23 of 140 messages, about 61000 of 98000 tokens` each
time it shortens a request (`docker compose logs workspace`).

This is a port of old Jammy's `jammy-progressive` context engine to Pydantic AI. It runs as a capability's
`prepare_model_request` hook, so it applies on every step of a reply, including long runs of tool calls.

## The context window

Set `CONTEXT_WINDOW` in `.env` to the model's window in tokens. Without it the sidecar uses what Pydantic AI knows
about `MODEL_NAME`, and otherwise 128,000. LiteLLM can't say, because Jammy's routes are wildcards. Set it lower than
the real window to compact sooner, for example to keep requests cheaper.

## Per-request settings

A reply request may carry an optional `compaction` object. Without it, auto-compact is on with 20 recent messages.

```json
{"compaction": {"enabled": true, "keep_recent": 20, "pins": [{"role": "user", "text": "Always deploy to staging first."}]}}
```

`keep_recent` is 4 to 60. There are at most five pins of up to 4,000 characters each. `enabled: false` sends the chat
exactly as it is. The page doesn't send this yet: the settings and the **Pin to context** button come with P20.
