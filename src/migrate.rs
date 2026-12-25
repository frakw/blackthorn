//! Moving a chat to another space, and bringing chats in from outside.
//!
//! A Claude chat moves to another space with Claude whole: its transcript
//! goes to Claude Code's folder there, owned by that space's user, so it
//! lists and continues as it was, and leaves the space it was in. Any other
//! way (a Codex or Antigravity chat, or into a space of another agent) the
//! chat is carried over: written out as Markdown into the other space, and
//! a new chat starts there that reads it, to go on from where it left off.
//! The old chat stays where it was.
//!
//! Import takes a file from elsewhere: a Claude Code transcript (.jsonl,
//! from ~/.claude/projects on a computer), a Codex session (.jsonl, from
//! ~/.codex/sessions), or a chat exported by blackthorn (its JSON, or the
//! OpenAI messages). A Claude transcript into a space with Claude comes in
//! whole; the rest is carried over the same way.

use crate::bridge::At;
use crate::config::CLAUDE;
use crate::export::{Message, Transcript};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;

/// The largest file imported, and transcript moved.
pub const MAX_IMPORT: usize = 64 << 20;

/// Where a chat went.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Moved {
    /// The space it is in now, and its id there.
    pub space: String,
    pub id: String,
    /// Carried over into a new chat (the old one stays), not moved whole.
    pub carried: bool,
    /// A chat of the space's bridged agent (Codex, Antigravity).
    pub bridged: bool,
    /// Which one ("codex", "antigravity").
    #[serde(default)]
    pub agent: String,
    /// What else to know.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

impl Moved {
    /// Its page on the web.
    pub fn page(&self) -> String {
        format!(
            "/space/{}/{}/chat/{}",
            crate::webauth::url_encode(&self.space),
            if self.bridged {
                crate::webauth::url_encode(&self.agent)
            } else {
                crate::agents::CLAUDE.into()
            },
            self.id
        )
    }
}

/// Moves (or carries over) a chat of space `name` to space `to`.
/// `bridged`: the chat is the bridged agent's, not Claude's.
pub fn chat_move(at: At, id: &str, bridged: bool, to: &str, by: &str) -> Result<Moved> {
    crate::sys::require_root()?;
    let name = at.space;
    if name == to {
        bail!("the chat is in {to} already");
    }
    let (_, state) = crate::ctx::read_only()?;
    let target = state.space(to)?;
    if !bridged && target.has(CLAUDE) {
        return move_claude(name, id, to);
    }
    let t = if bridged {
        crate::export::bridged(at, id)?
    } else {
        crate::export::claude(name, id)?
    };
    let from = format!("with {} in space {}", t.who, t.space);
    carry(&t, to, &from, by)
}

/// A Claude chat, whole, from one space with Claude to another.
fn move_claude(name: &str, id: &str, to: &str) -> Result<Moved> {
    let (_, state) = crate::ctx::read_only()?;
    let s = state.space(name)?;
    let r = crate::ops::claude_with(name, s, id)?;
    let tr = crate::ops::claude_of(to, state.space(to)?)?;
    let (id, path) = crate::ops::find_chat(&r.key, id)?;
    if crate::ops::main_conversation(s, r) == Some(id.as_str()) {
        bail!(
            "space {name} runs this chat; start a new chat or continue another one there, then move this one"
        );
    }
    if crate::ops::chat_files(&tr.key)
        .iter()
        .any(|(i, _)| *i == id)
    {
        bail!("space {to} has this chat already");
    }
    // One the hub started in a window of its own is stopped first.
    crate::ops::close_window(&r.key, &id)?;
    if crate::ops::chat_running(s, r, &id, &path) {
        bail!("this chat is running in the Claude app; end it there (or stop the space) first");
    }
    let text = read_own(&path, crate::ops::space_uid(&r.key)?)?;
    place_claude(tr, &id, &text)?;
    std::fs::remove_file(&path)?;
    let extra = path.with_extension("");
    if std::fs::symlink_metadata(&extra).is_ok_and(|m| m.is_dir()) {
        std::fs::remove_dir_all(&extra)?;
    }
    Ok(Moved {
        space: to.into(),
        id,
        ..Moved::default()
    })
}

/// A space's own file, read whole (up to `MAX_IMPORT`).
fn read_own(path: &std::path::Path, uid: u32) -> Result<String> {
    let mut buf = Vec::new();
    crate::sys::open_own(path, uid)?
        .take(MAX_IMPORT as u64 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > MAX_IMPORT {
        bail!("this chat is over {} MB", MAX_IMPORT >> 20);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Writes a Claude transcript as chat `id` of a space's Claude: in Claude
/// Code's folder for its work folder, as the space's user.
fn place_claude(r: &crate::state::Run, id: &str, text: &str) -> Result<()> {
    let dir = format!(
        ".claude/projects/{}",
        crate::ops::project_dir_name(&r.workdir())
    );
    crate::ops::write_as_space(&r.key, &dir, &format!("{id}.jsonl"), text)
}

/// Carries a chat over into space `to`: its Markdown saved there, and a
/// new chat that reads it: with the same agent if the space has it behind
/// a bridge, else another bridged agent's, else Claude's. `from` says where it came from.
pub fn carry(t: &Transcript, to: &str, from: &str, by: &str) -> Result<Moved> {
    let (cfg, state) = crate::ctx::read_only()?;
    let sp = state.space(to)?;
    let mut runs = sp.agents.iter().filter(|r| cfg.bridged(&r.agent));
    let first = runs.clone().next();
    let bridged = runs
        .find(|r| r.agent == t.agent)
        .or_else(|| {
            sp.agents
                .iter()
                .find(|r| cfg.bridged(&r.agent) && r.kind() == crate::agents::kind(&t.agent))
        })
        .or(first)
        .map(|r| r.agent.clone());
    if bridged.is_none() && !sp.has(CLAUDE) {
        bail!(
            "space {to} runs {}, whose chats are not on the hub",
            sp.agents_text()
        );
    }
    let md = crate::export::markdown(t);
    if md.len() > crate::chat::MAX_UPLOAD {
        bail!(
            "this chat is too long to carry over ({} MB as Markdown, {} MB at most); export it instead",
            md.len() >> 20,
            crate::chat::MAX_UPLOAD >> 20
        );
    }
    let file = crate::export::file_name(t, "md");
    let title: String = format!("{} (continued)", t.title)
        .chars()
        .take(80)
        .collect();
    let message = |path: &str| {
        format!(
            "This chat goes on from an earlier one {from}. All of it is in {path}: read it, then \
             say in a few lines where it left off and what was still to do."
        )
    };
    if let Some(agent) = bridged {
        let at = At::new(to, Some(&agent));
        let path = crate::bridge::upload(at, &file, md.as_bytes(), by)?;
        let with = crate::bridge::With {
            files: vec![path.clone()],
            ..Default::default()
        };
        let id = crate::bridge::new(at, &message(&path), &with, &title, by)?;
        return Ok(Moved {
            space: to.into(),
            id,
            carried: true,
            bridged: true,
            agent,
            note: String::new(),
        });
    }
    let r = crate::ops::claude_of(to, sp)?;
    let path = crate::chat::save_upload(r, &file, md.as_bytes())?;
    let o = crate::ops::chat_open(to, None, Some(&title), None)?;
    let note = match crate::chat::send(to, &o.id, &message(&format!("@{path}")), by) {
        Ok(()) => String::new(),
        Err(e) => format!(
            "the chat started, but its first message was not sent ({e:#}); ask it to read {path}"
        ),
    };
    Ok(Moved {
        space: to.into(),
        id: o.id,
        carried: true,
        bridged: false,
        agent: String::new(),
        note,
    })
}

/// Imports a chat from a file into space `name`.
pub fn import(name: &str, filename: &str, data: &[u8], by: &str) -> Result<Moved> {
    crate::sys::require_root()?;
    if data.len() > MAX_IMPORT {
        bail!("files up to {} MB", MAX_IMPORT >> 20);
    }
    let text = std::str::from_utf8(data).context("this is not a text file")?;
    let (_, state) = crate::ctx::read_only()?;
    let sp = state.space(name)?;
    let file: String = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    let from = format!("imported from the file {file}");
    match read_any(text)? {
        Source::Claude(id) if sp.has(CLAUDE) => {
            let r = crate::ops::claude_of(name, sp)?;
            let taken: Vec<String> = crate::ops::chat_files(&r.key)
                .into_iter()
                .map(|(i, _)| i)
                .collect();
            let (id, text) = match id {
                Some(i) if !taken.contains(&i) => (i, text.to_string()),
                _ => {
                    let new = uuid::Uuid::new_v4().to_string();
                    let text = with_session_id(text, &new);
                    (new, text)
                }
            };
            place_claude(r, &id, &text)?;
            crate::activity::record(
                &sp.key,
                "",
                by,
                "",
                &format!("imported the chat {} from {file}", &id[..8]),
            )?;
            Ok(Moved {
                space: name.into(),
                id,
                ..Moved::default()
            })
        }
        Source::Claude(_) => carry(&claude_transcript(text), name, &from, by),
        Source::Other(t) => carry(&t, name, &from, by),
    }
}

/// What a file holds.
#[derive(Debug, PartialEq)]
enum Source {
    /// A Claude Code transcript, with its session id if it has one.
    Claude(Option<String>),
    Other(Transcript),
}

const UNKNOWN: &str = "not a chat this hub knows: a Claude Code transcript (.jsonl), a Codex \
                       session (.jsonl), or a chat exported by blackthorn (JSON)";

fn read_any(text: &str) -> Result<Source> {
    // One JSON document: blackthorn's export, or OpenAI's messages.
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        if v["format"]
            .as_str()
            .is_some_and(|f| f.starts_with("blackthorn.chat/"))
        {
            let t: Transcript =
                serde_json::from_value(v).context("a blackthorn export, but not whole")?;
            return Ok(Source::Other(t));
        }
        let msgs = if v.is_array() { &v } else { &v["messages"] };
        if let Some(list) = msgs.as_array() {
            return Ok(Source::Other(openai_transcript(list, &v["metadata"])?));
        }
        // Else perhaps a transcript of one line.
    }
    let mut lines = Vec::new();
    for (n, l) in text.lines().enumerate() {
        if l.trim().is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(l)
            .with_context(|| format!("line {} is not JSON: {UNKNOWN}", n + 1))?;
        lines.push(v);
    }
    let kind = |v: &Value| v["type"].as_str().unwrap_or("").to_string();
    let claude = lines
        .iter()
        .any(|v| matches!(kind(v).as_str(), "user" | "assistant") && v["message"].is_object());
    let codex = lines
        .iter()
        .any(|v| kind(v) == "response_item" && v["payload"].is_object());
    if claude {
        let id = lines
            .iter()
            .filter_map(|v| v["sessionId"].as_str())
            .find(|s| uuid::Uuid::parse_str(s).is_ok())
            .map(|s| s.to_ascii_lowercase());
        return Ok(Source::Claude(id));
    }
    if codex {
        return Ok(Source::Other(codex_transcript(&lines)));
    }
    bail!(UNKNOWN)
}

/// The transcript with every line's sessionId set to `id`.
fn with_session_id(text: &str, id: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for l in text.lines() {
        match serde_json::from_str::<Value>(l) {
            Ok(mut v) if v.get("sessionId").is_some() => {
                v["sessionId"] = id.into();
                out.push_str(&v.to_string());
            }
            _ => out.push_str(l),
        }
        out.push('\n');
    }
    out
}

fn imported(agent: &str, who: &str) -> Transcript {
    Transcript {
        format: "blackthorn.chat/1".into(),
        agent: agent.into(),
        who: who.into(),
        exported: crate::state::now(),
        ..Transcript::default()
    }
}

fn titled(mut t: Transcript) -> Transcript {
    if t.title.is_empty() {
        t.title = t
            .messages
            .iter()
            .find(|m| m.role == "user")
            .map(|m| {
                m.text
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(60)
                    .collect()
            })
            .unwrap_or_else(|| "Imported chat".into());
    }
    t
}

fn claude_transcript(text: &str) -> Transcript {
    let mut t = imported(CLAUDE, "Claude");
    t.model = crate::chat::last_model(text);
    t.title = crate::ops::chat_title(text).unwrap_or_default();
    t.messages = crate::export::from_claude(crate::chat::parse(text));
    titled(t)
}

/// The text of a message's content: a string, or parts with text.
fn content_text(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn openai_transcript(list: &[Value], meta: &Value) -> Result<Transcript> {
    let mut t = imported(meta["agent"].as_str().unwrap_or("chat"), "the assistant");
    t.title = meta["title"].as_str().unwrap_or("").to_string();
    for m in list {
        let role = m["role"].as_str().unwrap_or("");
        if !matches!(role, "user" | "assistant") {
            continue;
        }
        let text = content_text(&m["content"]);
        if !text.trim().is_empty() {
            t.messages.push(Message {
                role: role.into(),
                text,
                ..Message::default()
            });
        }
    }
    if t.messages.is_empty() {
        bail!("no messages in it: {UNKNOWN}");
    }
    Ok(titled(t))
}

/// A Codex session (rollout): its response items.
fn codex_transcript(lines: &[Value]) -> Transcript {
    let mut t = imported(crate::config::CODEX, "Codex");
    for v in lines {
        let p = &v["payload"];
        match v["type"].as_str().unwrap_or("") {
            "session_meta" => t.id = p["id"].as_str().unwrap_or("").to_string(),
            "turn_context" => {
                if let Some(m) = p["model"].as_str() {
                    t.model = m.to_string();
                }
            }
            "response_item" => {}
            _ => continue,
        }
        match p["type"].as_str().unwrap_or("") {
            "message" => {
                let role = p["role"].as_str().unwrap_or("");
                let text = content_text(&p["content"]);
                let injected = [
                    "<environment_context>",
                    "<user_instructions>",
                    "# AGENTS.md",
                ]
                .iter()
                .any(|s| text.trim_start().starts_with(s));
                if matches!(role, "user" | "assistant") && !injected && !text.trim().is_empty() {
                    t.messages.push(Message {
                        role: role.into(),
                        text,
                        ..Message::default()
                    });
                }
            }
            "reasoning" => {
                let text = content_text(&p["summary"]);
                if !text.trim().is_empty() {
                    t.messages.push(Message {
                        role: "assistant".into(),
                        kind: "reasoning".into(),
                        text,
                        ..Message::default()
                    });
                }
            }
            "function_call" | "custom_tool_call" | "local_shell_call" => {
                let input = p["arguments"]
                    .as_str()
                    .or_else(|| p["input"].as_str())
                    .unwrap_or("")
                    .to_string();
                let args: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
                let cmd = if args["command"].is_null() {
                    &p["action"]["command"]
                } else {
                    &args["command"]
                };
                let line = match cmd {
                    Value::Array(a) => {
                        let words: Vec<&str> = a.iter().filter_map(|w| w.as_str()).collect();
                        crate::bridge::unwrap_shell(&words.join(" "))
                    }
                    Value::String(s) => s.clone(),
                    _ => String::new(),
                };
                let name = p["name"].as_str().unwrap_or("shell").to_string();
                t.messages.push(Message {
                    role: "tool".into(),
                    kind: if line.is_empty() { "tool" } else { "command" }.into(),
                    text: if line.is_empty() { name.clone() } else { line },
                    name,
                    input,
                    status: p["call_id"].as_str().unwrap_or("").to_string(),
                    ..Message::default()
                });
            }
            "function_call_output" | "custom_tool_call_output" => {
                let id = p["call_id"].as_str().unwrap_or("");
                let out = match &p["output"] {
                    Value::String(s) => s.clone(),
                    o => o["output"]
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| o.to_string()),
                };
                if let Some(m) = t
                    .messages
                    .iter_mut()
                    .rev()
                    .find(|m| m.role == "tool" && !id.is_empty() && m.status == id)
                {
                    m.output = out;
                }
            }
            _ => {}
        }
    }
    for m in t.messages.iter_mut().filter(|m| m.role == "tool") {
        m.status.clear();
    }
    titled(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_transcripts() {
        let text = "{\"type\":\"user\",\"sessionId\":\"4A1F0C2E-1111-4222-8333-444455556666\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n\
                    {\"type\":\"assistant\",\"sessionId\":\"4a1f0c2e-1111-4222-8333-444455556666\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n";
        assert_eq!(
            read_any(text).unwrap(),
            Source::Claude(Some("4a1f0c2e-1111-4222-8333-444455556666".into()))
        );
        let renamed = with_session_id(text, "x");
        assert_eq!(renamed.matches("\"sessionId\":\"x\"").count(), 2);
        let t = claude_transcript(text);
        assert_eq!(t.messages.len(), 2);
        assert_eq!(t.title, "hi");
    }

    #[test]
    fn codex_sessions() {
        let text = [
            r#"{"type":"session_meta","payload":{"id":"abc","cwd":"/x"}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-5"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>cwd</environment_context>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"list files"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"bash\",\"-lc\",\"ls\"]}","call_id":"c1"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"{\"output\":\"a.txt\"}"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"One file."}]}}"#,
        ]
        .join("\n");
        let Source::Other(t) = read_any(&text).unwrap() else {
            panic!("not codex")
        };
        assert_eq!(
            (t.id.as_str(), t.model.as_str(), t.title.as_str()),
            ("abc", "gpt-5", "list files")
        );
        assert_eq!(t.messages.len(), 3);
        assert_eq!(t.messages[1].role, "tool");
        assert_eq!(t.messages[1].output, "{\"output\":\"a.txt\"}");
        assert_eq!(t.messages[2].text, "One file.");
    }

    #[test]
    fn exports_and_messages() {
        let o = r#"{"messages":[{"role":"system","content":"be brief"},{"role":"user","content":"hi"},{"role":"assistant","content":[{"type":"text","text":"hello"}]}],"metadata":{"title":"Greeting"}}"#;
        let Source::Other(t) = read_any(o).unwrap() else {
            panic!("not messages")
        };
        assert_eq!((t.title.as_str(), t.messages.len()), ("Greeting", 2));
        assert_eq!(t.messages[1].text, "hello");
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(read_any(&json).unwrap(), Source::Other(t));
        assert!(read_any("hello").is_err());
        assert!(read_any("{\"a\":1}").is_err());
        // A transcript of one line.
        assert_eq!(
            read_any("{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}")
                .unwrap(),
            Source::Claude(None)
        );
    }
}
