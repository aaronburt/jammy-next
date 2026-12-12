use super::*;
use crate::store::Store;

fn settings() -> Settings {
    Settings {
        token: "t".into(),
        allowed: HashSet::from([1, 2]),
        approvers: HashSet::from([1]),
        channels: HashSet::from([100]),
        effort: None,
        tools: ToolLines::Summary,
        public_url: None,
    }
}

#[test]
fn only_allowed_users_are_answered_in_dms_listed_channels_their_threads_or_when_mentioned() {
    let s = settings();
    assert!(should_answer(&s, 1, false, true, 5, None, false), "a DM");
    assert!(should_answer(&s, 2, false, false, 100, None, false), "a listed channel");
    assert!(should_answer(&s, 2, false, false, 7, Some(100), false), "a thread in a listed channel");
    assert!(should_answer(&s, 1, false, false, 7, None, true), "a mention anywhere");
    assert!(!should_answer(&s, 1, false, false, 7, None, false), "an unlisted channel without a mention");
    assert!(!should_answer(&s, 3, false, true, 5, None, true), "a user who isn't on the list");
    assert!(!should_answer(&s, 1, true, true, 5, None, true), "a bot");
}

#[test]
fn settings_need_an_allow_list_and_approvers_default_to_it() {
    let vars = ["DISCORD_TOKEN", "DISCORD_ALLOWED_USERS", "DISCORD_APPROVERS", "DISCORD_CHANNELS", "DISCORD_LEVEL", "DISCORD_EFFORT", "DISCORD_TOOLS"];
    let clear = || vars.iter().for_each(|v| std::env::remove_var(v));
    clear();
    assert_eq!(Settings::from_env(), Ok(None));
    std::env::set_var("DISCORD_TOKEN", "abc");
    assert!(Settings::from_env().unwrap_err().contains("DISCORD_ALLOWED_USERS"));
    std::env::set_var("DISCORD_ALLOWED_USERS", "11, 22");
    let s = Settings::from_env().unwrap().unwrap();
    assert_eq!((s.allowed.clone(), s.approvers.clone(), s.channels.len()), (HashSet::from([11, 22]), HashSet::from([11, 22]), 0));
    std::env::set_var("DISCORD_APPROVERS", "11");
    assert_eq!(Settings::from_env().unwrap().unwrap().approvers, HashSet::from([11]));
    std::env::set_var("DISCORD_CHANNELS", "general");
    assert!(Settings::from_env().unwrap_err().contains("DISCORD_CHANNELS"));
    std::env::remove_var("DISCORD_CHANNELS");
    assert_eq!(Settings::from_env().unwrap().unwrap().effort, None);
    std::env::set_var("DISCORD_LEVEL", "critical");
    assert_eq!(Settings::from_env().unwrap().unwrap().effort, Some("high"));
    std::env::set_var("DISCORD_EFFORT", "low");
    assert_eq!(Settings::from_env().unwrap().unwrap().effort, Some("low"));
    std::env::set_var("DISCORD_EFFORT", "turbo");
    assert!(Settings::from_env().unwrap_err().contains("DISCORD_EFFORT"));
    std::env::remove_var("DISCORD_EFFORT");
    assert_eq!(Settings::from_env().unwrap().unwrap().tools, ToolLines::Summary);
    std::env::set_var("DISCORD_TOOLS", "off");
    assert_eq!(Settings::from_env().unwrap().unwrap().tools, ToolLines::Off);
    std::env::set_var("DISCORD_TOOLS", "loud");
    assert!(Settings::from_env().unwrap_err().contains("DISCORD_TOOLS"));
    clear();
}

#[test]
fn mentions_of_the_bot_are_taken_out() {
    assert_eq!(strip_mentions("<@42> what's up <@!42>", 42), "what's up");
    assert_eq!(strip_mentions("<@7> hi", 42), "<@7> hi");
}

#[test]
fn a_long_reply_splits_at_line_ends_within_the_limit() {
    assert_eq!(split_message("short", 50), vec!["short"]);
    let text = (0..40).map(|i| format!("line number {i}")).collect::<Vec<_>>().join("\n");
    let chunks = split_message(&text, 100);
    assert!(chunks.len() > 1);
    assert!(chunks.iter().all(|c| c.chars().count() <= 100));
    assert!(chunks.iter().all(|c| c.starts_with("line number")), "no line is cut in half: {chunks:?}");
    assert_eq!(chunks.join("\n"), text);
}

#[test]
fn a_code_block_cut_in_two_is_closed_and_opened_again() {
    let code = (0..30).map(|i| format!("echo {i}")).collect::<Vec<_>>().join("\n");
    let text = format!("Here:\n```sh\n{code}\n```\nDone.");
    let chunks = split_message(&text, 80);
    assert!(chunks.len() > 2);
    for chunk in &chunks {
        assert!(chunk.chars().count() <= 80, "{chunk}");
        assert_eq!(chunk.matches("```").count() % 2, 0, "every chunk has whole code blocks: {chunk}");
    }
    assert!(chunks[1].starts_with("```sh\n"));
    assert!(chunks.last().unwrap().ends_with("Done."));
}

#[test]
fn a_line_longer_than_a_message_is_cut() {
    let line = "x".repeat(250);
    let chunks = split_message(&line, 100);
    assert_eq!(chunks.iter().map(|c| c.len()).collect::<Vec<_>>(), vec![100, 100, 50]);
}

fn record(value: Value) -> Vec<u8> {
    format!("data: {value}\n\n").into_bytes()
}

fn event(name: &str, data: Value) -> Vec<u8> {
    record(json!({ "type": "data", "text": format!("event: {name}\ndata: {data}\n\n"), "ms": 1 }))
}

#[test]
fn the_reply_log_becomes_text_with_tool_status_lines() {
    let mut view = View::with_mode(ToolLines::All);
    assert_eq!(view.render(true), "-# Working…");
    let frames = [
        record(json!({ "type": "start", "status": 200, "sse": true })),
        event("reasoning", json!({ "delta": "hmm" })),
        event("text", json!({ "delta": "Let me look." })),
        event("tool.start", json!({ "id": "c1", "tool": "shell", "emoji": "💻", "label": "ls `x`" })),
        event("tool.start", json!({ "id": "c2", "tool": "recall", "emoji": "🧠", "label": "home" })),
        event("tool.end", json!({ "id": "c1", "ok": true, "output": "a" })),
        event("tool.end", json!({ "id": "c2", "ok": false, "output": "denied" })),
        event("text", json!({ "delta": "Found **a**." })),
    ];
    for frame in &frames {
        assert_eq!(apply(&mut view, frame), Step::Nothing);
    }
    assert_eq!(view.render(true), "Let me look.\n-# 💻 shell: `ls 'x'`\n-# 🧠 recall: `home` (failed)\nFound **a**.");
    assert_eq!(apply(&mut view, &record(json!({ "type": "done", "ms": 5 }))), Step::End { outputs: None });
}

#[test]
fn errors_stops_and_approvals_come_through() {
    let mut view = View::default();
    let approval = json!({ "id": "r1", "call": "c1", "tool": "shell", "args": { "command": "rm -rf /" }, "level": "high", "reason": "deletes" });
    assert_eq!(apply(&mut view, &event("approval", approval.clone())), Step::Approval(approval));
    assert_eq!(
        apply(&mut view, &event("approval.resolved", json!({ "id": "r1", "choice": "denied" }))),
        Step::Resolved { id: "r1".into(), choice: "denied".into() }
    );
    apply(&mut view, &record(json!({ "type": "error", "code": "workspace", "message": "The model provider returned 429" })));
    assert!(view.render(false).contains("**Something went wrong.** The model provider returned 429"));
    let mut view = View::default();
    view.text("Half");
    apply(&mut view, &record(json!({ "type": "stopped" })));
    assert_eq!(view.render(false), "Half\n-# Stopped.");
    let manifest = json!({ "id": "a", "files": [] });
    assert_eq!(apply(&mut View::default(), &record(json!({ "type": "done", "outputs": manifest.clone() }))), Step::End { outputs: Some(manifest) });
}

#[test]
fn approval_cards_say_what_wants_to_run_and_why() {
    let (body, tool) = approval_card(&json!({ "tool": "shell", "args": { "command": "cat /memory/x.md" }, "level": "medium", "reason": "It touches /memory" }));
    assert_eq!(tool, "shell");
    assert!(body.contains("```sh\ncat /memory/x.md\n```") && body.contains("Rated **medium** risk: It touches /memory"));
    let (body, _) = approval_card(&json!({ "tool": "recall", "label": "home-network", "args": { "name": "home-network" }, "level": null, "reason": "Discord chats can't read Jammy's memory without approval." }));
    assert!(body.contains("**recall**: `home-network`") && body.ends_with("without approval."));
}

#[test]
fn button_ids_carry_the_reply_and_the_request() {
    let reply = "0123456789abcdef0123456789abcdef";
    let id = custom_id("once", reply, "fedcba");
    assert!(id.len() <= 100);
    assert_eq!(parse_custom_id(&id), Some(("once", reply, "fedcba")));
    assert_eq!(parse_custom_id(&custom_id("stop", reply, "")), Some(("stop", reply, "")));
    assert_eq!(parse_custom_id(&custom_id("rm", reply, "x")), None);
    assert_eq!(parse_custom_id(&custom_id("once", "nope", "x")), None);
    assert_eq!(parse_custom_id("other:once"), None);
}

#[test]
fn each_channel_is_one_discord_chat_until_new_is_sent() {
    let store = Store::memory();
    let mut conn = store.conn();
    let (first, target) = add_turn(&mut conn, "100", "What's on the NAS?", "aaron", "r1", None).unwrap();
    assert_eq!((first["chat_id"].as_str(), first["message_id"].as_str()), (Some(target.0.as_str()), Some(target.1.as_str())));
    assert_eq!(first["channel"], "discord");
    assert_eq!(first["reasoning_effort"], "medium");
    let chat_id = first["chat_id"].as_str().unwrap().to_owned();
    let chat = chats::load(&conn, &chat_id).unwrap().unwrap();
    assert_eq!((chat["source"].as_str(), chat["title"].as_str()), (Some("discord"), Some("What's on the NAS?")));
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!((messages[1]["reply"].as_str(), messages[1]["id"].as_str()), (Some("r1"), first["message_id"].as_str()));
    let sent = first["messages"].as_array().unwrap();
    assert_eq!(sent.last().unwrap(), &json!({ "role": "user", "content": "What's on the NAS?" }));

    // The reply is written in, as the server does when it ends.
    chats::finish_reply(&mut conn, &chat_id, first["message_id"].as_str().unwrap(), "r1", |_| {
        ("Checking.\n`💻 shell: ls /nas`\nTwo folders.".into(), serde_json::Map::new())
    })
    .unwrap();
    let (second, _) = add_turn(&mut conn, "100", "And the second?", "aaron", "r2", None).unwrap();
    assert_eq!(second["chat_id"].as_str(), Some(chat_id.as_str()));
    let sent: Vec<_> = second["messages"].as_array().unwrap().iter().map(|m| (m["role"].as_str().unwrap(), m["content"].as_str().unwrap())).collect();
    assert_eq!(&sent[1..], &[("user", "What's on the NAS?"), ("assistant", "Checking.\n\nTwo folders."), ("user", "And the second?")]);

    unlink(&conn, "100").unwrap();
    let (third, _) = add_turn(&mut conn, "100", "Fresh start", "aaron", "r3", None).unwrap();
    assert_ne!(third["chat_id"].as_str(), Some(chat_id.as_str()));
    assert!(chats::load(&conn, &chat_id).unwrap().is_some(), "the old chat stays in History");
    let (other, _) = add_turn(&mut conn, "200", "Hi", "aaron", "r4", None).unwrap();
    assert_ne!(other["chat_id"], third["chat_id"]);
}

#[test]
fn the_bot_answers_its_own_slash_commands_and_leaves_the_rest_to_the_agent() {
    assert_eq!(own_command("!new"), Some(Command::New));
    assert_eq!(own_command("/new"), Some(Command::New));
    assert_eq!(own_command("/WHY"), Some(Command::Why));
    assert_eq!(own_command("/help"), Some(Command::Help));
    assert_eq!(own_command("/model glm"), Some(Command::PageOnly("model".into())));
    assert_eq!(own_command("/sh ls"), None, "the agent runs /sh, under the safety rules");
    assert_eq!(own_command("/etc/hosts"), None);
    let help = help_text();
    assert!(help.contains("`/why`") && help.contains("`/remember <what to save>`"), "{help}");
}

#[test]
fn why_says_the_route_and_any_raised_effort_of_the_latest_reply() {
    assert!(why_text(None).starts_with("There's no reply"));
    let chat = json!({ "messages": [
        { "role": "user", "content": "fix the build" },
        { "role": "assistant", "content": "ok", "by": { "model": "go/glm-5.3", "effort": "medium" },
          "routed": { "model": "go/glm-5.3", "route": "code", "effort": "medium", "reason": "a build error" },
          "raised": [{ "from": "medium", "to": "high", "reason": "tricky linker issue" }] },
        { "role": "assistant", "content": "" },
    ]});
    let text = why_text(Some(&chat));
    assert!(text.contains("**Model** go/glm-5.3"), "{text}");
    assert!(text.contains("**Route** code, picked from the first message. “a build error”"), "{text}");
    assert!(text.contains("**Effort** medium → high, raised by Jammy. “tricky linker issue”"), "{text}");
    let picked = json!({ "messages": [{ "role": "assistant", "content": "hi", "by": { "model": "m", "effort": "low" } }] });
    assert!(why_text(Some(&picked)).contains("not routed"));
}

fn tool_frames() -> Vec<Vec<u8>> {
    vec![
        event("text", json!({ "delta": "Looking." })),
        event("tool.start", json!({ "id": "c1", "tool": "read_page", "emoji": "🌐", "label": "https://a" })),
        event("tool.end", json!({ "id": "c1", "ok": true })),
        event("tool.start", json!({ "id": "c2", "tool": "read_page", "emoji": "🌐", "label": "https://b" })),
        event("tool.end", json!({ "id": "c2", "ok": false })),
        event("tool.start", json!({ "id": "c3", "tool": "web_search", "emoji": "🔎", "label": "nuggets" })),
        event("text", json!({ "delta": "Found it." })),
    ]
}

#[test]
fn summary_mode_counts_the_tool_calls_in_one_line() {
    let mut view = View::with_mode(ToolLines::Summary);
    for frame in tool_frames() {
        apply(&mut view, &frame);
    }
    assert_eq!(
        view.render(true),
        "Looking.\nFound it.\n\n-# 3 tool calls: 🌐 read_page ×2 · 🔎 web_search, 1 failed\n-# 🔎 web_search: `nuggets` …"
    );
    apply(&mut view, &event("tool.end", json!({ "id": "c3", "ok": true })));
    assert_eq!(view.render(false), "Looking.\nFound it.\n\n-# 3 tool calls: 🌐 read_page ×2 · 🔎 web_search, 1 failed");
    let mut quiet = View::with_mode(ToolLines::Summary);
    apply(&mut quiet, &event("text", json!({ "delta": "Hi." })));
    assert_eq!(quiet.render(false), "Hi.", "no tools, no summary line");
}

#[test]
fn off_mode_hides_tool_calls_but_still_says_it_is_working() {
    let mut view = View::with_mode(ToolLines::Off);
    apply(&mut view, &event("tool.start", json!({ "id": "c1", "tool": "read_page", "emoji": "🌐", "label": "https://a" })));
    assert_eq!(view.render(true), "-# Working…");
    let mut view = View::with_mode(ToolLines::Off);
    for frame in tool_frames() {
        apply(&mut view, &frame);
    }
    assert_eq!(view.render(false), "Looking.\nFound it.");
    // Approval requests still reach the bot, which posts them as cards.
    let asked = apply(&mut view, &event("approval", json!({ "id": "a1", "tool": "shell" })));
    assert!(matches!(asked, Step::Approval(_)));
}

#[test]
fn tool_line_modes_parse() {
    assert_eq!(ToolLines::parse(""), Some(ToolLines::Summary));
    assert_eq!(ToolLines::parse("ALL"), Some(ToolLines::All));
    assert_eq!(ToolLines::parse("hide"), Some(ToolLines::Off));
    assert_eq!(ToolLines::parse("loud"), None);
    assert_eq!(own_command("/tools off"), None, "there is no per-channel command; DISCORD_TOOLS decides");
}
