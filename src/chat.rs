//! A chat in the web UI: what it says (read from its transcript), what its
//! terminal is doing, and typing into it.
//!
//! Typing goes to the Claude Code the hub runs for the chat, in its tmux
//! window, as a paste followed by Enter: the same as a person at that
//! terminal. Nothing is typed while Claude Code is asking a question;
//! those answers are buttons the person presses, seeing the question.

use crate::ops::{
    chat_running, chat_windows, claude_of, claude_with, find_chat, main_conversation,
};
use crate::state::{Run, Space};
use crate::sys::open_own;
use crate::{ctx, paths, sys};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Stdio;

/// The most of a transcript read at once.
const WINDOW: u64 = 4 << 20;
/// The longest text kept of one message, and of a tool's input or result.
const MAX_TEXT: usize = 40_000;
const MAX_TOOL: usize = 6_000;
/// The largest file uploaded to a chat.
pub const MAX_UPLOAD: usize = 10 << 20;

/// One thing said or done in a chat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Item {
    /// "user", "assistant" (Markdown), "tool" (a tool used), "result" (what
    /// it gave back), "note" (a command, or something else small).
    pub kind: String,
    pub text: String,
    /// A tool's name; a tool use's id (a result names it too).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// One line about a tool use: the command, the file...
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub error: bool,
    /// The language of a tool's text, to colour it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lang: String,
    /// The account that sent a message from the hub (the chat page, or
    /// "hub:<user>" for thorn chat send).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// What the chat's terminal shows.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Screen {
    /// "idle", "busy" (working: Escape stops it), "asking" (a question with
    /// choices), "stopped" (not running), "elsewhere" (running, but not in
    /// a terminal of the hub: in the Claude app).
    pub state: String,
    /// The question, and its choices (the key to press, what it says).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Feed {
    pub items: Vec<Item>,
    /// Where to read from next time.
    pub offset: u64,
    /// The transcript was read from its start (or a window before its
    /// end): the page should start over with these items.
    pub reset: bool,
    /// Older messages were left out: they end at `start`.
    pub cut: bool,
    #[serde(default)]
    pub start: u64,
    pub title: String,
    pub screen: Screen,
    /// The hub can type into it (it runs in a terminal of the hub).
    pub typing: bool,
    /// The space is signed out of Claude: nothing sent gets an answer.
    #[serde(default)]
    pub signed_out: bool,
    /// The model of Claude's latest answer read now (empty: none read).
    #[serde(default)]
    pub model: String,
    /// The space's settings: its model and effort level, if set.
    #[serde(default)]
    pub model_setting: String,
    #[serde(default)]
    pub effort: String,
    /// How far the account asking may go with the space (set by the API).
    #[serde(default)]
    pub level: Option<crate::state::Level>,
    /// Root commands of the space waiting for approval (set by the API,
    /// for an account that may decide on them).
    #[serde(default)]
    pub asks: Vec<crate::asks::Ask>,
    /// Messages Claude Code holds until it gets to them, next first.
    #[serde(default)]
    pub queued: Vec<String>,
}

/// The models and effort levels the chat page offers (Claude Code's
/// /model and /effort take these).
pub const MODELS: &[&str] = &["opus", "sonnet", "haiku", "fable"];
pub const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max", "auto"];

/// The model of the latest answer in transcript lines.
pub fn last_model(text: &str) -> String {
    text.lines()
        .rev()
        .filter(|l| l.contains("\"assistant\""))
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| v["message"]["model"].as_str().map(String::from))
        .find(|m| m.starts_with("claude"))
        .unwrap_or_default()
}

/// The model and effort level in the space's Claude Code settings.
fn settings(r: &Run) -> (String, String) {
    let path = r.home().join(".claude/settings.json");
    let Ok(uid) = crate::ops::space_uid(&r.key) else {
        return Default::default();
    };
    let Ok(f) = open_own(&path, uid) else {
        return Default::default();
    };
    let mut text = String::new();
    let _ = f.take(256 * 1024).read_to_string(&mut text);
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let get = |k: &str| v[k].as_str().unwrap_or("").chars().take(60).collect();
    (get("model"), get("effortLevel"))
}

/// A chat by (the start of) its id, and its transcript; a new chat the
/// hub runs has none until its first message, so by its whole id.
fn locate(s: &Space, r: &Run, id: &str) -> Result<(String, Option<std::path::PathBuf>)> {
    match find_chat(&r.key, id) {
        Ok((id, path)) => Ok((id, Some(path))),
        Err(e) => {
            let id = id.trim().to_ascii_lowercase();
            if uuid::Uuid::parse_str(&id).is_ok() && target(s, r, &id).is_some() {
                Ok((id, None))
            } else {
                Err(e)
            }
        }
    }
}

/// The chat's transcript from `from` on (None: its latest part), and its
/// terminal.
pub fn feed(name: &str, id: &str, from: Option<u64>, before: Option<u64>) -> Result<Feed> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    let s = state.space(name)?;
    let r = claude_with(name, s, id)?;
    let signed_out = !crate::ops::logged_in(&cfg, r);
    let (id, path) = locate(s, r, id)?;
    let (model_setting, effort) = settings(r);
    let Some(path) = path else {
        return Ok(Feed {
            reset: from.is_none(),
            screen: screen(s, r, &id, Path::new("")),
            typing: true,
            signed_out,
            model_setting,
            effort,
            ..Feed::default()
        });
    };
    let mut f = open_own(&path, crate::ops::space_uid(&r.key)?)?;
    let len = f.metadata()?.len();
    if let Some(before) = before {
        return earlier(&mut f, before.min(len), &s.key, &id);
    }
    let (start, reset) = match from {
        Some(o) if o <= len && len - o <= WINDOW => (o, false),
        _ => (len.saturating_sub(WINDOW), true),
    };
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    (&mut f).take(len - start).read_to_end(&mut buf)?;
    let mut text = &buf[..];
    let cut = reset && start > 0;
    let mut start = start;
    if cut {
        // From the first whole line.
        let skip = text
            .iter()
            .position(|&b| b == b'\n')
            .map_or(text.len(), |i| i + 1);
        text = &text[skip..];
        start += skip as u64;
    }
    // Only whole lines; a line being written is read next time.
    let whole = text.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let offset = len - (text.len() - whole) as u64;
    let lines = String::from_utf8_lossy(&text[..whole]);
    let mut items = parse(&lines);
    senders(&mut items, &s.key, &id);
    let model = last_model(&lines);
    let typing = target(s, r, &id).is_some();
    let screen = screen(s, r, &id, &path);
    let queued = if matches!(screen.state.as_str(), "busy" | "asking") {
        let start = len.saturating_sub(QUEUE_WINDOW);
        f.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        (&mut f).take(len - start).read_to_end(&mut tail)?;
        waiting(&String::from_utf8_lossy(&tail))
    } else {
        Vec::new()
    };
    // The name is near the end; read again with each start over.
    let title = if reset {
        crate::ops::chat_title(&String::from_utf8_lossy(text))
            .map(|t| crate::ops::shown_title(&id, t))
            .unwrap_or_default()
    } else {
        String::new()
    };
    Ok(Feed {
        items,
        offset,
        reset,
        cut,
        start,
        title,
        screen,
        typing,
        signed_out,
        model,
        model_setting,
        effort,
        level: None,
        asks: Vec::new(),
        queued,
    })
}

/// How much of a transcript's end is read for the messages waiting.
const QUEUE_WINDOW: u64 = 1 << 20;

/// The messages typed while Claude worked that it has not got to yet, as
/// the transcript logs its queue. It may start amid them.
fn waiting(text: &str) -> Vec<String> {
    let mut q: Vec<String> = Vec::new();
    for l in text.lines().filter(|l| l.contains("\"queue-operation\"")) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else {
            continue;
        };
        if v["type"] != "queue-operation" {
            continue;
        }
        let content = v["content"].as_str();
        match v["operation"].as_str() {
            Some("enqueue") => q.push(content.unwrap_or("").to_string()),
            Some("dequeue") if !q.is_empty() => {
                q.remove(0);
            }
            Some("remove") => {
                if let Some(i) = q.iter().position(|m| Some(m.as_str()) == content) {
                    q.remove(i);
                }
            }
            Some("popAll") => q.clear(),
            _ => {}
        }
    }
    // Others than people queue things too.
    q.retain(|m| user_note(m).is_some_and(|i| i.kind == "user"));
    q.into_iter().map(|m| clip(&m, MAX_TEXT)).collect()
}

/// Marks the messages sent from the hub with who sent them, matching
/// them in order with what the space's log recorded.
pub fn senders(items: &mut [Item], key: &str, id: &str) {
    if !items.iter().any(|i| i.kind == "user") {
        return;
    }
    let mut sent = crate::activity::sent_to(key, id);
    for it in items.iter_mut().filter(|i| i.kind == "user") {
        if let Some(at) = sent.iter().position(|(_, m)| m.trim() == it.text.trim()) {
            it.by = Some(sent.remove(at).0);
        }
    }
}

/// The messages before `before` (where an earlier read started, so at a
/// line's start): a window's worth, from a whole line.
fn earlier(f: &mut std::fs::File, before: u64, key: &str, id: &str) -> Result<Feed> {
    let mut start = before.saturating_sub(WINDOW);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.take(before - start).read_to_end(&mut buf)?;
    let mut text = &buf[..];
    if start > 0 {
        let skip = text
            .iter()
            .position(|&b| b == b'\n')
            .map_or(text.len(), |i| i + 1);
        text = &text[skip..];
        start += skip as u64;
    }
    let mut items = parse(&String::from_utf8_lossy(text));
    senders(&mut items, key, id);
    Ok(Feed {
        items,
        cut: start > 0,
        start,
        ..Feed::default()
    })
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… ({} more characters)", &s[..end], s.len() - end)
}

/// The text of a tool result's content: a string, or text parts.
fn content_text(c: &serde_json::Value) -> String {
    match c {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(a) => a
            .iter()
            .filter_map(|x| match x["type"].as_str() {
                Some("text") => x["text"].as_str().map(String::from),
                Some("image") => Some("[image]".into()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A line about a tool use: its command, file, pattern or address.
fn tool_summary(input: &serde_json::Value) -> String {
    for k in [
        "command",
        "file_path",
        "notebook_path",
        "pattern",
        "url",
        "query",
        "description",
        "prompt",
    ] {
        if let Some(v) = input[k].as_str() {
            let line = v.lines().next().unwrap_or("");
            return line.chars().take(160).collect();
        }
    }
    String::new()
}

/// A tool use's input, for reading: an edit as its lines out and in,
/// else the input as JSON.
fn tool_text(name: &str, input: &serde_json::Value) -> String {
    let diff = |old: &str, new: &str| {
        let mut t = String::new();
        for l in old.lines() {
            t.push_str(&format!("- {l}\n"));
        }
        for l in new.lines() {
            t.push_str(&format!("+ {l}\n"));
        }
        t
    };
    let text = match name {
        "Edit" => diff(
            input["old_string"].as_str().unwrap_or(""),
            input["new_string"].as_str().unwrap_or(""),
        ),
        "MultiEdit" => input["edits"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| {
                diff(
                    e["old_string"].as_str().unwrap_or(""),
                    e["new_string"].as_str().unwrap_or(""),
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        "Write" => input["content"].as_str().unwrap_or("").to_string(),
        "Bash" => input["command"].as_str().unwrap_or("").to_string(),
        _ => serde_json::to_string_pretty(input).unwrap_or_default(),
    };
    clip(&text, MAX_TOOL)
}

/// A user message's text, unless it is one a tool or command made.
fn user_note(t: &str) -> Option<Item> {
    let t = t.trim();
    let tag = |name: &str| -> Option<String> {
        let open = format!("<{name}>");
        let close = format!("</{name}>");
        let a = t.find(&open)? + open.len();
        let b = t[a..].find(&close)? + a;
        Some(t[a..b].trim().to_string())
    };
    if let Some(cmd) = tag("command-name") {
        let args = tag("command-args").unwrap_or_default();
        return Some(note(format!("{cmd} {args}").trim().to_string()));
    }
    if let Some(out) = tag("local-command-stdout") {
        return (!out.is_empty()).then(|| note(clip(&out, MAX_TOOL)));
    }
    if t.starts_with('<') || t.is_empty() {
        return None;
    }
    Some(Item {
        kind: "user".into(),
        text: clip(t, MAX_TEXT),
        name: None,
        id: None,
        summary: String::new(),
        error: false,
        lang: String::new(),
        by: None,
    })
}

fn note(text: String) -> Item {
    Item {
        kind: "note".into(),
        text,
        name: None,
        id: None,
        summary: String::new(),
        error: false,
        lang: String::new(),
        by: None,
    }
}

/// The items of transcript lines.
pub fn parse(text: &str) -> Vec<Item> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["isMeta"].as_bool() == Some(true) || v["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        let content = &v["message"]["content"];
        match v["type"].as_str() {
            Some("user") => match content {
                serde_json::Value::String(s) => out.extend(user_note(s)),
                serde_json::Value::Array(parts) => {
                    for p in parts {
                        match p["type"].as_str() {
                            Some("text") => out.extend(user_note(p["text"].as_str().unwrap_or(""))),
                            Some("image") => out.push(Item {
                                kind: "user".into(),
                                text: "[image]".into(),
                                name: None,
                                id: None,
                                summary: String::new(),
                                error: false,
                                lang: String::new(),
                                by: None,
                            }),
                            Some("tool_result") => out.push(Item {
                                kind: "result".into(),
                                text: clip(&content_text(&p["content"]), MAX_TOOL),
                                name: None,
                                id: p["tool_use_id"].as_str().map(String::from),
                                summary: String::new(),
                                error: p["is_error"].as_bool() == Some(true),
                                lang: String::new(),
                                by: None,
                            }),
                            _ => {}
                        }
                    }
                }
                _ => {}
            },
            // Sent while Claude worked, and read in the middle of it.
            Some("attachment")
                if v["attachment"]["type"] == "queued_command"
                    && v["attachment"]["commandMode"] == "prompt" =>
            {
                match &v["attachment"]["prompt"] {
                    serde_json::Value::String(s) => out.extend(user_note(s)),
                    parts => {
                        let t = content_text(parts);
                        out.extend(user_note(&t));
                    }
                }
            }
            Some("assistant") => {
                for p in content.as_array().into_iter().flatten() {
                    match p["type"].as_str() {
                        Some("text") => {
                            let t = p["text"].as_str().unwrap_or("").trim();
                            if !t.is_empty() {
                                out.push(Item {
                                    kind: "assistant".into(),
                                    text: clip(t, MAX_TEXT),
                                    name: None,
                                    id: None,
                                    summary: String::new(),
                                    error: false,
                                    lang: String::new(),
                                    by: None,
                                });
                            }
                        }
                        Some("tool_use") => {
                            let name = p["name"].as_str().unwrap_or("tool").to_string();
                            let lang = match name.as_str() {
                                "Bash" => "sh".to_string(),
                                "Write" => crate::highlight::lang_of_path(
                                    p["input"]["file_path"].as_str().unwrap_or(""),
                                )
                                .to_string(),
                                "Edit" | "MultiEdit" => String::new(),
                                _ => "json".to_string(),
                            };
                            out.push(Item {
                                kind: "tool".into(),
                                text: tool_text(&name, &p["input"]),
                                summary: tool_summary(&p["input"]),
                                name: Some(name),
                                id: p["id"].as_str().map(String::from),
                                error: false,
                                lang,
                                by: None,
                            });
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The tmux window the hub runs the chat in, if it does.
fn target(s: &Space, r: &Run, id: &str) -> Option<String> {
    if sys::unit_state(&paths::space_unit(&r.key)) != "active" {
        return None;
    }
    if main_conversation(s, r) == Some(id) {
        return Some("main".into());
    }
    chat_windows(&r.key)
        .into_iter()
        .find(|w| id.starts_with(w.as_str()))
        .map(|w| format!("chat-{w}"))
}

/// tmux on the space's server, as the space's user (see sys::command_as).
fn tmux(r: &Run, args: &[&str]) -> Result<String> {
    let sock = paths::tmux_socket(&r.key);
    let sock = sock.to_str().context("socket path")?;
    let mut all = vec!["-S", sock];
    all.extend_from_slice(args);
    sys::output_as(&r.user(), "tmux", &all)
}

fn screen(s: &Space, r: &Run, id: &str, path: &Path) -> Screen {
    let Some(t) = target(s, r, id) else {
        return Screen {
            state: if chat_running(s, r, id, path) {
                "elsewhere"
            } else {
                "stopped"
            }
            .into(),
            ..Screen::default()
        };
    };
    match tmux(r, &["capture-pane", "-p", "-J", "-t", &t]) {
        Ok(text) => read_screen(&text),
        Err(_) => Screen {
            state: "stopped".into(),
            ..Screen::default()
        },
    }
}

/// Whether Claude Code asks something in the chat window named after `w`
/// (the start of the chat's id).
pub fn window_asks(r: &Run, w: &str) -> bool {
    tmux(r, &["capture-pane", "-p", "-J", "-t", &format!("chat-{w}")])
        .is_ok_and(|text| read_screen(&text).state == "asking")
}

/// Whether the chat window named after `w` rests: Claude Code neither
/// at work in it nor asking.
pub fn window_rests(r: &Run, w: &str) -> bool {
    tmux(r, &["capture-pane", "-p", "-J", "-t", &format!("chat-{w}")])
        .is_ok_and(|text| read_screen(&text).state == "idle")
}

/// What Claude Code's terminal shows: a question with numbered choices
/// near its end, working ("esc to interrupt"), or waiting.
pub fn read_screen(text: &str) -> Screen {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let end = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(0, |i| i + 1);
    let tail = &lines[end.saturating_sub(30)..end];
    // Choices: "❯ 1. Yes", "  2. Yes, and don't ask again", ...
    let mut choices: Vec<(String, String)> = Vec::new();
    let mut first = None;
    let mut last = 0;
    for (i, l) in tail.iter().enumerate() {
        let inner = l.trim_start().trim_start_matches(['│', '|']).trim_start();
        let t = inner.trim_start_matches(['❯', '>', '›']).trim_start();
        let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
        let rest = (digits.len() == 1)
            .then(|| t[1..].strip_prefix(". "))
            .flatten();
        let Some(rest) = rest else {
            continue;
        };
        if digits == "1" {
            // A new list starts.
            choices.clear();
            first = Some(i);
        }
        if digits == (choices.len() + 1).to_string() {
            let label = rest.trim().trim_end_matches(['│', '|']).trim();
            choices.push((digits, label.to_string()));
            last = i;
        }
    }
    // Claude Code shows its input line again once it stops asking: a
    // numbered list above that is something it wrote.
    let input_after = tail.iter().skip(last + 1).any(|l| {
        let t = l.trim_start().trim_start_matches(['│', '|']).trim_start();
        (t.starts_with('>') || t.starts_with('❯'))
            && !t[t.char_indices().nth(1).map_or(t.len(), |(i, _)| i)..]
                .trim_start()
                .starts_with(|c: char| c.is_ascii_digit())
    });
    // A dialog of Claude Code's own ("Enter to confirm · Esc to cancel")
    // stands above the input line, which stays on the screen: a question
    // all the same, and what is typed meanwhile is not sent.
    let dialog = tail.iter().skip(last + 1).any(|l| {
        let l = l.to_ascii_lowercase();
        l.contains("enter to confirm") || l.contains("esc to cancel")
    });
    if choices.len() >= 2 && (!input_after || dialog) {
        let at = first.unwrap_or(0);
        let question = question_above(&tail[..at]);
        return Screen {
            state: "asking".into(),
            question,
            choices,
        };
    }
    let busy = tail
        .iter()
        .any(|l| l.to_ascii_lowercase().contains("esc to interrupt"));
    Screen {
        state: if busy { "busy" } else { "idle" }.into(),
        ..Screen::default()
    }
}

/// The question that ends right above its choices. Empty lines may part it
/// from them; a dialog that starts at a rule is taken whole, title and all.
fn question_above(lines: &[&str]) -> String {
    let rule = |l: &str| {
        let l = l.trim();
        !l.is_empty() && l.chars().all(|c| "╭╰─╮╯".contains(c))
    };
    let bare = |l: &str| {
        l.trim()
            .trim_matches(['│', '|', '╭', '╰', '─', '╮', '╯'])
            .trim()
            .to_string()
    };
    let numbered = |l: &str| {
        let mut c = l.chars();
        c.next().is_some_and(|d| d.is_ascii_digit()) && c.as_str().starts_with(". ")
    };
    let end = lines
        .iter()
        .rposition(|l| !bare(l).is_empty())
        .map_or(0, |i| i + 1);
    let near = &lines[end.saturating_sub(10)..end];
    let whole = near.iter().rposition(|l| rule(l)).map(|i| &near[i + 1..]);
    let mut out: Vec<String> = match whole {
        Some(dialog) => dialog
            .iter()
            .rev()
            .map(|l| bare(l))
            .take_while(|l| !numbered(l))
            .filter(|l| !l.is_empty())
            .collect(),
        None => near
            .iter()
            .rev()
            .map(|l| bare(l))
            .take_while(|l| !l.is_empty() && !numbered(l))
            .collect(),
    };
    out.truncate(8);
    out.reverse();
    out.join("\n")
}

/// Waits up to `limit` for Claude Code to show its input line in window
/// `t`; whether it did.
fn wait_for_input(r: &Run, t: &str, limit: std::time::Duration) -> bool {
    let until = std::time::Instant::now() + limit;
    loop {
        if tmux(r, &["capture-pane", "-p", "-J", "-t", t]).is_ok_and(|text| has_input_line(&text)) {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// Whether Claude Code's screen shows its input line ("> ", "❯ ", in its
/// box or not).
pub fn has_input_line(text: &str) -> bool {
    text.lines().any(|l| {
        let t = l.trim_start().trim_start_matches(['│', '|']).trim_start();
        t.starts_with('>') || t.starts_with('❯')
    })
}

/// The running chat's tmux window, or why there is none.
fn typing_target(name: &str, id: &str) -> Result<(Space, Run, String, std::path::PathBuf)> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?.clone();
    let r = claude_with(name, &s, id)?.clone();
    let (id, path) = locate(&s, &r, id)?;
    let path = path.unwrap_or_else(|| std::path::PathBuf::from(format!("{id}.jsonl")));
    let Some(t) = target(&s, &r, &id) else {
        if chat_running(&s, &r, &id, &path) {
            bail!("this chat runs in the Claude app, not in a terminal of the hub: type there");
        }
        bail!("this chat is not running: continue it first");
    };
    Ok((s, r, t, path))
}

/// Types a message into the chat and sends it; `by` is recorded with it.
pub fn send(name: &str, id: &str, text: &str, by: &str) -> Result<()> {
    let text = text.trim_end();
    if text.trim().is_empty() {
        bail!("nothing to send");
    }
    if text.len() > 100_000 {
        bail!("that message is too long");
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        bail!("the message holds control characters");
    }
    let (s, r, t, path) = typing_target(name, id)?;
    // A chat just started takes a few seconds to show its input line, and
    // what is typed before that is lost.
    if !wait_for_input(&r, &t, std::time::Duration::from_secs(45)) {
        bail!("Claude has not started in this chat yet; send it again in a moment");
    }
    let now = screen(&s, &r, id_of(&path), &path);
    if now.state == "asking" {
        bail!("Claude is asking a question; answer it first");
    }
    let sock = paths::tmux_socket(&r.key);
    let sock = sock.to_str().context("socket path")?;
    let buffer = format!("bt-chat-{t}");
    let mut child = sys::command_as(&r.user(), "tmux")?
        .args(["-S", sock, "load-buffer", "-b", &buffer, "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("tmux load-buffer")?;
    child
        .stdin
        .take()
        .context("tmux stdin")?
        .write_all(text.as_bytes())?;
    if !child.wait()?.success() {
        bail!("tmux could not take the message");
    }
    // As a paste, so lines are not sent one by one.
    tmux(&r, &["paste-buffer", "-p", "-d", "-b", &buffer, "-t", &t])?;
    std::thread::sleep(std::time::Duration::from_millis(300));
    tmux(&r, &["send-keys", "-t", &t, "Enter"])?;
    // Claude Code takes it at once. Text still in its input line a few
    // seconds on was not sent: something of Claude Code's own took the keys.
    let mut left = true;
    for _ in 0..12 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let typed = tmux(&r, &["capture-pane", "-p", "-J", "-t", &t])
            .is_ok_and(|screen| still_typed(&screen, text));
        if !typed {
            left = false;
            break;
        }
    }
    if left {
        bail!(
            "Claude did not take the message: it is still in Claude's input line. \
             Claude may be showing something of its own; look at its terminal"
        );
    }
    crate::activity::record(&s.key, id_of(&path), by, text, "")?;
    Ok(())
}

/// Whether a message just typed is still in Claude Code's input line,
/// rather than sent. The input line is the lowest line that starts with
/// the prompt and is closed by a rule (or is the last thing on the
/// screen): a message above, sent already, is followed by its answer.
pub fn still_typed(screen: &str, text: &str) -> bool {
    let first: String = text
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(12)
        .collect();
    let prompt = |l: &str| -> Option<String> {
        let t = l.trim_start().trim_start_matches(['│', '|']).trim_start();
        let typed = t.strip_prefix('❯').or_else(|| t.strip_prefix('>'))?;
        Some(typed.trim().trim_end_matches(['│', '|']).trim().to_string())
    };
    let lines: Vec<&str> = screen.lines().collect();
    let Some(at) = lines.iter().rposition(|l| prompt(l).is_some()) else {
        return false;
    };
    let mut rest = lines[at + 1..].iter();
    let input = lines[at].trim_start().starts_with(['│', '|'])
        || loop {
            match rest.next() {
                None => break true,
                Some(l) if l.trim_start().starts_with(['─', '━', '╰']) => break true,
                Some(l) if l.trim().is_empty() => break rest.all(|l| l.trim().is_empty()),
                // More lines of the same message.
                Some(l) if l.starts_with(' ') => {}
                Some(_) => break false,
            }
        };
    let typed = prompt(lines[at]).unwrap_or_default();
    input
        && !typed.is_empty()
        && (typed.starts_with("[Pasted text") || (!first.is_empty() && typed.starts_with(&first)))
}

fn id_of(path: &Path) -> &str {
    path.file_stem().and_then(|s| s.to_str()).unwrap_or("")
}

/// Keys the chat page may press: Escape (stop), and a choice's number
/// while Claude Code asks.
pub fn key(name: &str, id: &str, key: &str, by: &str) -> Result<()> {
    let (s, r, t, path) = typing_target(name, id)?;
    // The question a number answers, to know it again below.
    let mut asked = None;
    let what = match key {
        "Escape" => "stopped Claude".to_string(),
        k if k.len() == 1 && k.chars().all(|c| c.is_ascii_digit()) => {
            let now = screen(&s, &r, id_of(&path), &path);
            let Some((_, label)) = now.choices.iter().find(|(n, _)| n == k) else {
                bail!("Claude is not asking that any more; look again");
            };
            let what = format!(
                "answered {:?} with {k}. {label}",
                now.question.lines().last().unwrap_or("")
            );
            asked = Some((now.question, now.choices));
            what
        }
        _ => bail!("the chat page does not press {key:?}"),
    };
    tmux(&r, &["send-keys", "-t", &t, key])?;
    // Some of Claude Code's dialogs only move to the choice, and take it
    // on Enter ("Enter to confirm"): if the same one still stands, with
    // its cursor on that choice, confirm it.
    if let Some((question, choices)) = asked {
        std::thread::sleep(std::time::Duration::from_millis(600));
        let stands = tmux(&r, &["capture-pane", "-p", "-J", "-t", &t]).is_ok_and(|text| {
            let now = read_screen(&text);
            now.state == "asking"
                && now.question == question
                && now.choices == choices
                && text.to_ascii_lowercase().contains("enter to confirm")
                && chosen(&text).as_deref() == Some(key)
        });
        if stands {
            tmux(&r, &["send-keys", "-t", &t, "Enter"])?;
        }
    }
    crate::activity::record(&s.key, id_of(&path), by, "", &what)?;
    Ok(())
}

/// The number of the choice a question's cursor is on ("❯ 2. Not now").
fn chosen(screen: &str) -> Option<String> {
    screen.lines().rev().find_map(|l| {
        let t = l.trim_start().strip_prefix('❯')?.trim_start();
        let (n, rest) = t.split_once('.')?;
        (n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()) && rest.starts_with(' '))
            .then(|| n.to_string())
    })
}

/// A file for the chat: saved, as the space's user, in .uploads in the
/// chat's folder. Its path there, to mention as @path.
pub fn upload(name: &str, id: &str, filename: &str, data: &[u8], by: &str) -> Result<String> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?;
    let r = claude_with(name, s, id)?;
    let (chat, _) = locate(s, r, id)?;
    let rel = save_upload(r, filename, data)?;
    crate::activity::record(&s.key, &chat, by, "", &format!("added the file {rel}"))?;
    Ok(rel)
}

/// Saves a file, as the space's user, in .uploads in its folder: the
/// path there (.uploads/<time>-<name>).
pub fn save_upload(s: &Run, filename: &str, data: &[u8]) -> Result<String> {
    if data.len() > MAX_UPLOAD {
        bail!("files up to {} MB", MAX_UPLOAD >> 20);
    }
    let clean: String = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .take(80)
        .collect();
    let clean = clean.trim_start_matches(['.', '-']);
    let clean = if clean.is_empty() { "file" } else { clean };
    let stamp = humantime::format_rfc3339_seconds(std::time::SystemTime::now())
        .to_string()
        .replace([':', '-'], "")
        .replace('T', "-")
        .trim_end_matches('Z')
        .to_string();
    let rel = format!(".uploads/{stamp}-{clean}");
    let dir = s.workdir();
    // As the space's user: a link it planted leads nowhere it may not
    // write. And for a while only: `set -C` still opens a FIFO it put at
    // the name, which would wait for a reader for good.
    let mut child = sys::command_as(&paths::unix_user(&s.key), "sh")?
        .arg("-c")
        .arg("umask 077 && cd \"$1\" && set -C && mkdir -p .uploads && cat > \"$2\"")
        .arg("sh")
        .arg(&dir)
        .arg(&rel)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("running sh as the space")?;
    child.stdin.take().context("stdin")?.write_all(data)?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "could not save the file: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(rel)
}

/// A picture sent with a message of `agent`'s chats (a name in .uploads),
/// for the chat page: a real file of the space's own, reached without
/// following a link it may have put there.
pub fn picture(space: &str, agent: &str, file: &str) -> Result<Vec<u8>> {
    sys::require_root()?;
    let rel = format!(".uploads/{file}");
    if !crate::bridge::upload_ok(&rel) || !crate::bridge::is_picture(&rel) {
        bail!("no such picture");
    }
    let (_, state) = ctx::read_only()?;
    let s = state.space(space)?;
    s.run(agent)
        .with_context(|| format!("space {space} has no {agent}"))?;
    // The one named first, then its others of the kind: a Claude chat's
    // page does not say which of the space's Claudes it is with.
    let kind = crate::agents::kind(agent);
    let mut runs: Vec<&Run> = s.agents.iter().filter(|r| r.agent == agent).collect();
    runs.extend(s.of_kind(kind).filter(|r| r.agent != agent));
    let mut last = None;
    for r in runs {
        match picture_of(r, file) {
            Ok(data) => return Ok(data),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no such picture")))
}

fn picture_of(r: &Run, file: &str) -> Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    let uid = crate::ops::space_uid(&r.key)?;
    let dir = sys::dir_in(&r.home(), &r.dir)?.context("no such picture")?;
    let up = sys::dir_in(
        Path::new(&format!("/proc/self/fd/{}", dir.as_raw_fd())),
        ".uploads",
    )?
    .context("no such picture")?;
    let path = format!("/proc/self/fd/{}/{file}", up.as_raw_fd());
    let Ok(f) = open_own(Path::new(&path), uid) else {
        bail!("no such picture");
    };
    let mut data = Vec::new();
    f.take(MAX_UPLOAD as u64 + 1).read_to_end(&mut data)?;
    if data.len() > MAX_UPLOAD {
        bail!("that picture is too large");
    }
    Ok(data)
}

/// The pictures a message mentions as files added on the hub
/// (@.uploads/…): their names there.
pub fn pictures_in(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter_map(|w| w.strip_prefix('@'))
        .filter(|w| w.starts_with(".uploads/"))
        .filter_map(crate::bridge::picture_of)
        .take(20)
        .map(str::to_string)
        .collect()
}

/// A slash command the chat page offers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SlashCommand {
    pub name: String,
    pub about: String,
}

const BUILT_IN: &[(&str, &str)] = &[
    ("compact", "Summarise the chat so far, to free room"),
    ("context", "How full the context is"),
    ("cost", "What this chat has used"),
    ("model", "Choose the model"),
    ("rename", "Name this chat (shows in the Claude app)"),
    ("review", "Review a pull request"),
    ("init", "Write a CLAUDE.md for this folder"),
    ("memory", "Edit Claude's memory files"),
    ("status", "Version, model, account"),
    ("help", "Every command"),
    (
        "clear",
        "Start over (a new chat: this page stops following it)",
    ),
];

/// Built-in commands, then the space's own (commands and skills, of the
/// space's user and of its folder).
pub fn commands(name: &str) -> Result<Vec<SlashCommand>> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = claude_of(name, state.space(name)?)?;
    let uid = crate::ops::space_uid(&s.key)?;
    let mut out: Vec<SlashCommand> = BUILT_IN
        .iter()
        .map(|(n, a)| SlashCommand {
            name: n.to_string(),
            about: a.to_string(),
        })
        .collect();
    let home = s.home().join(".claude");
    let work = s.workdir().join(".claude");
    for base in [&home, &work] {
        own_commands(&base.join("commands"), "", uid, 0, &mut out);
        own_skills(&base.join("skills"), uid, &mut out);
    }
    out.truncate(300);
    Ok(out)
}

/// The `description:` of a Markdown file's front matter.
fn description(path: &Path, uid: u32) -> String {
    let Ok(f) = open_own(path, uid) else {
        return String::new();
    };
    let mut head = String::new();
    let _ = f.take(4096).read_to_string(&mut head);
    head.lines()
        .find_map(|l| l.strip_prefix("description:"))
        .map(|d| {
            d.trim()
                .trim_matches(['"', '\''])
                .chars()
                .take(160)
                .collect()
        })
        .unwrap_or_default()
}

fn real_dir(e: &std::fs::DirEntry) -> bool {
    e.file_type().is_ok_and(|t| t.is_dir())
}

fn own_commands(dir: &Path, prefix: &str, uid: u32, depth: u32, out: &mut Vec<SlashCommand>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with('.') {
            continue;
        }
        if real_dir(&e) && depth < 3 {
            own_commands(&e.path(), &format!("{prefix}{n}:"), uid, depth + 1, out);
        } else if let Some(stem) = n.strip_suffix(".md") {
            if e.file_type().is_ok_and(|t| t.is_file()) {
                out.push(SlashCommand {
                    name: format!("{prefix}{stem}"),
                    about: description(&e.path(), uid),
                });
            }
        }
    }
}

fn own_skills(dir: &Path, uid: u32, out: &mut Vec<SlashCommand>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with('.') || !real_dir(&e) {
            continue;
        }
        out.push(SlashCommand {
            about: description(&e.path().join("SKILL.md"), uid),
            name: n,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_waiting_for_claude() {
        let op = |op: &str, c: &str| {
            serde_json::json!({"type": "queue-operation", "operation": op, "content": c})
                .to_string()
        };
        let text = [
            op("dequeue", ""),
            op("enqueue", "one"),
            op("enqueue", "<task-notification>x</task-notification>"),
            op("enqueue", "two"),
            op("enqueue", "three"),
            op("dequeue", ""),
            op("remove", "two"),
        ]
        .join("\n");
        assert_eq!(waiting(&text), ["three"]);
        // Read while Claude was at work: shown as any message.
        let a = serde_json::json!({"type": "attachment", "attachment": {
            "type": "queued_command", "commandMode": "prompt", "prompt": "two"}});
        let items = parse(&a.to_string());
        assert_eq!(
            (items[0].kind.as_str(), items[0].text.as_str()),
            ("user", "two")
        );
        let t = "look @.uploads/20261129-101500-shot.png @.uploads/a.txt @x.png";
        assert_eq!(pictures_in(t), ["20261129-101500-shot.png"]);
    }

    #[test]
    fn transcript_items() {
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":"check the disks"}}"#,
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"meta"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":"Looking."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"df -h\nmore","description":"disks"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"/dev/sda1 50%","is_error":false}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"/a","old_string":"x","new_string":"y"}}]}}"#,
            r#"{"type":"user","message":{"content":"<command-name>/compact</command-name><command-args></command-args>"}}"#,
            r#"{"type":"user","message":{"content":"<local-command-stdout></local-command-stdout>"}}"#,
            r#"not json"#,
        ];
        let items = parse(&lines.join("\n"));
        let kinds: Vec<&str> = items.iter().map(|i| i.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["user", "assistant", "tool", "result", "tool", "note"]
        );
        assert_eq!(items[2].summary, "df -h");
        assert_eq!(items[2].text, "df -h\nmore");
        assert_eq!(items[3].id.as_deref(), Some("t1"));
        assert_eq!(items[4].text, "- x\n+ y\n");
        assert_eq!(items[5].text, "/compact");
    }

    #[test]
    fn a_dialog_over_the_input_line_is_a_question() {
        // As Claude Code 2.1 showed it on a hub: the message typed
        // meanwhile sits in the input line below, unsent.
        let screen = "  - 之後匯入的新照片如果符合，頁面會提示。\n\
            ────────────────────────────\n\
            \x20 Teach auto mode about your environment?\n\
            \x20 Auto mode works better when it knows your environment. Takes about a minute.\n\
            \x20 ❯ 1. Yes\n\
            \x20   2. Not now\n\
            \x20   3. Don't show again\n\
            \x20 Enter to confirm · Esc to cancel\n\
            ────────────────────────────\n\
            ❯ 可以\n\
            ────────────────────────────\n\
            \x20 ⏵⏵ auto mode on (shift+tab to cycle)\n";
        let s = read_screen(screen);
        assert_eq!(s.state, "asking");
        assert_eq!(s.choices.len(), 3);
        assert_eq!(s.choices[1], ("2".to_string(), "Not now".to_string()));
        assert!(s
            .question
            .starts_with("Teach auto mode about your environment?"));
        // Newer versions leave empty lines around the text.
        let airy = screen
            .replace("  Auto mode works", "\n  Auto mode works")
            .replace("  ❯ 1. Yes", "\n  ❯ 1. Yes")
            .replace("  Enter to confirm", "\n  Enter to confirm");
        let s = read_screen(&airy);
        assert_eq!((s.state.as_str(), s.choices.len()), ("asking", 3));
        assert_eq!(
            s.question,
            "Teach auto mode about your environment?\n\
             Auto mode works better when it knows your environment. Takes about a minute."
        );
        assert!(still_typed(screen, "可以"));
        assert_eq!(chosen(screen).as_deref(), Some("1"));
        assert_eq!(
            chosen(
                &screen
                    .replace("  ❯ 1. Yes", "    1. Yes")
                    .replace("    2. Not", "  ❯ 2. Not")
            )
            .as_deref(),
            Some("2")
        );
        // Sent: the input line is empty again, the message above it.
        let sent = "❯ 可以\n\n● 好。\n────\n❯ \n────\n  ⏵⏵ auto mode on\n";
        assert!(!still_typed(sent, "可以"));
        assert_eq!(read_screen(sent).state, "idle");
        // A long paste shows as a mark, not as its text.
        assert!(still_typed(
            "────\n❯ [Pasted text #1 +12 lines]\n────\n",
            "a\nb"
        ));
        // Another message than the one typed (a hint Claude Code shows).
        assert!(!still_typed(
            "────\n❯ Try \"fix the tests\"\n────\n",
            "hello"
        ));
        assert!(!still_typed("no prompt here", "hello"));
        // Sent, and Claude Code shows no input line for a moment: the
        // message above is no input line.
        assert!(!still_typed(
            "❯ 可以\n\n● 好。\n  ⎿ done\n✻ Thinking…\n",
            "可以"
        ));
        // Two lines typed, and the older box.
        assert!(still_typed(
            "────\n❯ first line\n  second\n────\n",
            "first line\nsecond"
        ));
        assert!(still_typed(
            "╭────╮\n│ > hello there │\n╰────╯\n",
            "hello there"
        ));
        // A terminal with nothing else under what was typed.
        assert!(still_typed("> hi\n> unheard words\n\n\n", "unheard words"));
    }

    #[test]
    fn screens_read() {
        let asking = "\
╭──────────────────────────────╮
│ Bash command                 │
│   rm -rf /tmp/x              │
│ Do you want to proceed?      │
│ ❯ 1. Yes                     │
│   2. Yes, and don't ask again │
│   3. No, and tell Claude what to do differently (esc) │
╰──────────────────────────────╯
";
        let s = read_screen(asking);
        assert_eq!(s.state, "asking");
        assert_eq!(s.choices.len(), 3);
        assert_eq!(s.choices[0], ("1".to_string(), "Yes".to_string()));
        assert!(
            s.question.contains("Do you want to proceed?"),
            "{}",
            s.question
        );
        assert_eq!(
            read_screen("✻ Thinking… (esc to interrupt)\n> ").state,
            "busy"
        );
        assert_eq!(read_screen("> \n  ? for shortcuts").state, "idle");
        // A numbered list in Claude's answer is not a question... unless
        // it is the last thing shown; then it is offered, and the page
        // shows it with the screen's text to judge by.
        assert_eq!(read_screen("1. one\nsome text\n> ").state, "idle");
        assert_eq!(
            read_screen("Options:\n1. one\n2. two\n\n> \n? for shortcuts").state,
            "idle"
        );
        let again = "1. old\n2. list\nDo you want to make this edit?\n❯ 1. Yes\n  2. No";
        let s = read_screen(again);
        assert_eq!(s.state, "asking");
        assert_eq!(s.choices[1].1, "No");
        assert_eq!(s.question, "Do you want to make this edit?");
    }

    #[test]
    fn latest_model() {
        let t = [
            r#"{"type":"assistant","message":{"model":"claude-sonnet-5-5","content":[]}}"#,
            r#"{"type":"assistant","message":{"model":"claude-opus-5-5","content":[]}}"#,
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[]}}"#,
        ]
        .join("\n");
        assert_eq!(last_model(&t), "claude-opus-5-5");
        assert_eq!(last_model("{}"), "");
    }

    #[test]
    fn clipped_on_a_character() {
        let t = clip("ééé", 3);
        assert!(t.starts_with('é') && t.contains("more characters"));
    }
}
