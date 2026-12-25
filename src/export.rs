//! One chat, exported: read whole from Claude Code's transcript or from the
//! bridge (Codex, an ACP agent), into one shape, then written out as
//! Markdown, a page of HTML, blackthorn's JSON, or the messages list most
//! AI tools read (OpenAI's chat format: role and content).

use crate::map::esc;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};

/// The most of a Claude transcript exported; a longer one loses its start.
const MAX_READ: u64 = 64 << 20;
/// The turns asked of the bridge (all it keeps, as a rule).
const BRIDGE_TURNS: u32 = 500;

/// The formats: name, what to call it, its file's type and extension.
pub const FORMATS: &[(&str, &str, &str, &str)] = &[
    ("md", "Markdown", "text/markdown; charset=utf-8", "md"),
    ("html", "HTML", "text/html; charset=utf-8", "html"),
    ("json", "JSON", "application/json", "json"),
    (
        "openai",
        "Chat messages (OpenAI format)",
        "application/json",
        "openai.json",
    ),
];

/// The format named, or an error naming those there are.
pub fn format(name: &str) -> Result<(&'static str, &'static str, &'static str, &'static str)> {
    FORMATS
        .iter()
        .find(|f| f.0 == name)
        .copied()
        .with_context(|| {
            format!(
                "no format {name:?}: {}",
                FORMATS.iter().map(|f| f.0).collect::<Vec<_>>().join(", ")
            )
        })
}

/// A chat, whole.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Transcript {
    /// "blackthorn.chat/1".
    pub format: String,
    pub space: String,
    /// "claude", "codex", "antigravity"…; and its name to show.
    pub agent: String,
    pub who: String,
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Unix seconds.
    pub exported: u64,
    /// Its start was left out (too long, or older than the bridge keeps).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    pub messages: Vec<Message>,
}

/// One thing said or done.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Message {
    /// "user", "assistant", "tool" (a command, an edit, a tool used), or
    /// "event" (a note, an error).
    pub role: String,
    /// More of what it is: "reasoning", "plan" (assistant); "command",
    /// "files", "search", "tool" (tool); "note", "error" (event).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// The message; for a tool, one line of what it did.
    pub text: String,
    /// A tool's name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// A tool's input, and what it gave back.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub input: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub error: bool,
    /// The account that sent it from the hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// Files that came with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

fn new(space: &str, agent: &str, who: &str, id: &str) -> Transcript {
    Transcript {
        format: "blackthorn.chat/1".into(),
        space: space.into(),
        agent: agent.into(),
        who: who.into(),
        id: id.into(),
        exported: crate::state::now(),
        ..Transcript::default()
    }
}

/// A Claude chat of a space, by (the start of) its id.
pub fn claude(name: &str, id: &str) -> Result<Transcript> {
    crate::sys::require_root()?;
    let (_, state) = crate::ctx::read_only()?;
    let s = state.space(name)?;
    let r = crate::ops::claude_with(name, s, id)?;
    let (id, path) = crate::ops::find_chat(&r.key, id)?;
    let mut f = crate::sys::open_own(&path, crate::ops::space_uid(&r.key)?)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(MAX_READ);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.take(len - start).read_to_end(&mut buf)?;
    let mut text = &buf[..];
    if start > 0 {
        let skip = text
            .iter()
            .position(|&b| b == b'\n')
            .map_or(text.len(), |i| i + 1);
        text = &text[skip..];
    }
    let lines = String::from_utf8_lossy(text);
    let mut items = crate::chat::parse(&lines);
    crate::chat::senders(&mut items, &s.key, &id);
    let mut t = new(name, crate::config::CLAUDE, "Claude", &id);
    t.partial = start > 0;
    t.model = crate::chat::last_model(&lines);
    t.title = crate::ops::chat_title(&lines)
        .map(|x| crate::ops::shown_title(&id, x))
        .unwrap_or_default();
    t.messages = from_claude(items);
    if t.title.is_empty() {
        t.title = first_words(&t.messages);
    }
    Ok(t)
}

/// A chat of a space's bridged agent (Codex, an ACP agent), by its id.
pub fn bridged(at: crate::bridge::At, id: &str) -> Result<Transcript> {
    let f = crate::bridge::feed(at, id, 0, BRIDGE_TURNS)?;
    let mut t = new(at.space, &f.agent, &f.who, id);
    t.partial = f.more;
    t.model = f.model.clone();
    t.title = f.title.clone();
    t.messages = from_bridge(f.items);
    if t.title.is_empty() {
        t.title = first_words(&t.messages);
    }
    Ok(t)
}

fn first_words(messages: &[Message]) -> String {
    messages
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
        .unwrap_or_else(|| "Chat".to_string())
}

/// Claude Code's items: a tool's result goes with its use.
pub fn from_claude(items: Vec<crate::chat::Item>) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    for it in items {
        match it.kind.as_str() {
            "user" | "assistant" => out.push(Message {
                role: it.kind,
                text: it.text,
                by: it.by,
                ..Message::default()
            }),
            "tool" => out.push(Message {
                role: "tool".into(),
                kind: "tool".into(),
                text: if it.summary.is_empty() {
                    it.name.clone().unwrap_or_default()
                } else {
                    it.summary
                },
                name: it.name.unwrap_or_default(),
                input: it.text,
                status: it.id.unwrap_or_default(),
                ..Message::default()
            }),
            "result" => {
                let used = it.id.as_deref().and_then(|id| {
                    out.iter_mut()
                        .rev()
                        .find(|m| m.role == "tool" && m.status == id && m.output.is_empty())
                });
                match used {
                    Some(m) => {
                        m.output = it.text;
                        m.error = it.error;
                    }
                    None => out.push(Message {
                        role: "tool".into(),
                        kind: "result".into(),
                        output: it.text,
                        error: it.error,
                        ..Message::default()
                    }),
                }
            }
            _ => out.push(Message {
                role: "event".into(),
                kind: "note".into(),
                text: it.text,
                error: it.error,
                ..Message::default()
            }),
        }
    }
    // The tool use's id only paired the results.
    for m in out.iter_mut().filter(|m| m.role == "tool") {
        m.status = if m.error {
            "failed".into()
        } else {
            String::new()
        };
    }
    out
}

/// The bridge's items.
pub fn from_bridge(items: Vec<crate::bridge::Item>) -> Vec<Message> {
    items
        .into_iter()
        .map(|it| {
            let failed = it.status == "failed" || it.exit.is_some_and(|e| e != 0);
            let (role, kind, name) = match it.kind.as_str() {
                "user" => ("user", "", ""),
                "agent" => ("assistant", "", ""),
                "reasoning" | "plan" => ("assistant", it.kind.as_str(), ""),
                "command" => ("tool", "command", "shell"),
                "files" => ("tool", "files", "edit"),
                "search" => ("tool", "search", "search"),
                "tool" => ("tool", "tool", ""),
                "error" => ("event", "error", ""),
                _ => ("event", "note", ""),
            };
            let tool = role == "tool";
            Message {
                role: role.into(),
                kind: kind.into(),
                name: name.into(),
                output: if tool {
                    it.detail.clone()
                } else {
                    String::new()
                },
                status: if tool {
                    it.status.clone()
                } else {
                    String::new()
                },
                error: failed || it.kind == "error",
                by: it.by,
                files: it
                    .files
                    .iter()
                    .map(|f| crate::bridge::shown_name(f).to_string())
                    .collect(),
                text: if tool || it.detail.is_empty() {
                    it.text
                } else {
                    format!("{}\n\n{}", it.text, it.detail)
                },
                input: String::new(),
            }
        })
        .collect()
}

/// The transcript in a format (see `FORMATS`).
pub fn render(t: &Transcript, format: &str) -> Result<String> {
    Ok(match format {
        "md" => markdown(t),
        "html" => html(t),
        "json" => serde_json::to_string_pretty(t)? + "\n",
        "openai" => serde_json::to_string_pretty(&openai(t))? + "\n",
        other => bail!("no format {other:?}: md, html, json, openai"),
    })
}

/// A file name for it: the space, and the chat's title or id.
pub fn file_name(t: &Transcript, format: &str) -> String {
    let ext = self::format(format).map(|f| f.3).unwrap_or("txt");
    let mut slug = String::new();
    for c in t.title.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let space: String = t
        .space
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let id8: String =
        t.id.chars()
            .take(8)
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
    if slug.is_empty() {
        format!("{space}-{id8}.{ext}")
    } else {
        format!("{space}-{slug}-{id8}.{ext}")
    }
}

fn when(secs: u64) -> String {
    humantime::format_rfc3339_seconds(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
        .to_string()
}

fn about(t: &Transcript) -> String {
    let mut s = format!(
        "{} chat {} in space {}, exported {}",
        t.who,
        t.id,
        t.space,
        when(t.exported)
    );
    if !t.model.is_empty() {
        s.push_str(&format!("; model {}", t.model));
    }
    if t.partial {
        s.push_str("; its start is left out");
    }
    s
}

/// A fence longer than any run of backticks in the text.
fn fenced(text: &str, lang: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}{lang}\n{}\n{fence}\n", text.trim_end_matches('\n'))
}

pub fn markdown(t: &Transcript) -> String {
    let mut out = format!("# {}\n\n_{}_\n", t.title.replace('\n', " "), about(t));
    for m in &t.messages {
        out.push('\n');
        match m.role.as_str() {
            "user" => {
                out.push_str(&match &m.by {
                    Some(by) => format!("## You ({by})\n\n"),
                    None => "## You\n\n".to_string(),
                });
                out.push_str(m.text.trim());
                out.push('\n');
                if !m.files.is_empty() {
                    out.push_str(&format!("\nFiles: {}\n", m.files.join(", ")));
                }
            }
            "assistant" => {
                match m.kind.as_str() {
                    "reasoning" => out.push_str(&format!("### {} thinking\n\n", t.who)),
                    "plan" => out.push_str(&format!("### {}'s plan\n\n", t.who)),
                    _ => out.push_str(&format!("## {}\n\n", t.who)),
                }
                out.push_str(m.text.trim());
                out.push('\n');
            }
            "tool" => {
                let head = if m.name.is_empty() {
                    m.kind.clone()
                } else {
                    m.name.clone()
                };
                out.push_str(&format!(
                    "**{head}**{}: `{}`\n",
                    if m.error { " (failed)" } else { "" },
                    m.text.lines().next().unwrap_or("").replace('`', "'")
                ));
                if !m.input.is_empty() && m.input.trim() != m.text.trim() {
                    out.push('\n');
                    out.push_str(&fenced(&m.input, ""));
                }
                if !m.output.is_empty() {
                    out.push('\n');
                    out.push_str(&fenced(&m.output, ""));
                }
            }
            _ => {
                out.push_str(&format!(
                    "> {}{}\n",
                    if m.error { "Error: " } else { "" },
                    m.text.trim().replace('\n', "\n> ")
                ));
            }
        }
    }
    out
}

const STYLE: &str = "body{font:15px/1.55 system-ui,sans-serif;max-width:860px;margin:2rem auto;padding:0 1rem;\
color:#1f2328;background:#fff}h1{font-size:1.5rem;margin:0}.about{color:#59636e;font-size:.85rem;margin:.3rem 0 \
1.5rem}.m{margin:1rem 0;padding:.7rem 1rem;border-radius:10px}.user{background:#eef3fb;margin-left:15%}\
.assistant{background:#f6f8fa}.who{font-weight:600;font-size:.8rem;color:#59636e;margin-bottom:.3rem}\
.reasoning,.plan{background:#fbf8ef}.tool,.event{background:none;border:1px solid #d1d9e0;padding:.4rem .8rem;\
font-size:.88rem}.bad{border-color:#d1242f}summary{cursor:pointer}pre{background:#f6f8fa;padding:.6rem;\
overflow:auto;border-radius:6px;font-size:.82rem}.user pre,.assistant pre{background:#fff}code{font-size:.9em}\
table{border-collapse:collapse}td,th{border:1px solid #d1d9e0;padding:.2rem .5rem}\
@media(prefers-color-scheme:dark){body{background:#0d1117;color:#e6edf3}.about,.who{color:#9198a1}\
.user{background:#15233a}.assistant,pre{background:#161b22}.reasoning,.plan{background:#221d10}\
.tool,.event,td,th{border-color:#3d444d}.user pre,.assistant pre{background:#0d1117}}";

pub fn html(t: &Transcript) -> String {
    let mut body = String::new();
    for m in &t.messages {
        match m.role.as_str() {
            "user" => body.push_str(&format!(
                "<div class=\"m user\"><div class=\"who\">You{}</div><div style=\"white-space:pre-wrap\">{}</div>{}</div>",
                m.by.as_ref().map(|b| format!(" ({})", esc(b))).unwrap_or_default(),
                esc(m.text.trim()),
                if m.files.is_empty() {
                    String::new()
                } else {
                    format!("<div class=\"who\">Files: {}</div>", esc(&m.files.join(", ")))
                }
            )),
            "assistant" => body.push_str(&format!(
                "<div class=\"m assistant {}\"><div class=\"who\">{}</div>{}</div>",
                esc(&m.kind),
                esc(&match m.kind.as_str() {
                    "reasoning" => format!("{} thinking", t.who),
                    "plan" => format!("{}'s plan", t.who),
                    _ => t.who.clone(),
                }),
                crate::markdown::to_html(&m.text)
            )),
            "tool" => {
                let head = if m.name.is_empty() { &m.kind } else { &m.name };
                let mut inner = String::new();
                if !m.input.is_empty() && m.input.trim() != m.text.trim() {
                    inner.push_str(&format!("<pre>{}</pre>", esc(&m.input)));
                }
                if !m.output.is_empty() {
                    inner.push_str(&format!("<pre>{}</pre>", esc(&m.output)));
                }
                let line = format!(
                    "<b>{}</b>{} <code>{}</code>",
                    esc(head),
                    if m.error { " (failed)" } else { "" },
                    esc(m.text.lines().next().unwrap_or(""))
                );
                body.push_str(&if inner.is_empty() {
                    format!("<div class=\"m tool{}\">{line}</div>", if m.error { " bad" } else { "" })
                } else {
                    format!(
                        "<details class=\"m tool{}\"><summary>{line}</summary>{inner}</details>",
                        if m.error { " bad" } else { "" }
                    )
                });
            }
            _ => body.push_str(&format!(
                "<div class=\"m event{}\" style=\"white-space:pre-wrap\">{}</div>",
                if m.error { " bad" } else { "" },
                esc(m.text.trim())
            )),
        }
    }
    format!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\"><meta name=\"viewport\" \
         content=\"width=device-width,initial-scale=1\"><meta name=\"generator\" content=\"blackthorn\">\
         <title>{}</title><style>{STYLE}</style></head><body><h1>{}</h1><p class=\"about\">{}</p>{body}</body></html>\n",
        esc(&t.title),
        esc(&t.title),
        esc(&about(t))
    )
}

/// The conversation as role and content, the way most AI tools take it:
/// what was said, without the tools' work or the thinking.
pub fn openai(t: &Transcript) -> serde_json::Value {
    let mut msgs: Vec<serde_json::Value> = Vec::new();
    let mut last = "";
    for m in &t.messages {
        let role = match (m.role.as_str(), m.kind.as_str()) {
            ("user", _) => "user",
            ("assistant", "") => "assistant",
            _ => continue,
        };
        let text = m.text.trim();
        if text.is_empty() {
            continue;
        }
        if role == last {
            if let Some(c) = msgs.last_mut().and_then(|v| v.get_mut("content")) {
                *c = serde_json::Value::String(format!("{}\n\n{text}", c.as_str().unwrap_or("")));
                continue;
            }
        }
        msgs.push(serde_json::json!({"role": role, "content": text}));
        last = role;
    }
    let mut v = serde_json::json!({"messages": msgs});
    if !t.model.is_empty() {
        v["model"] = t.model.clone().into();
    }
    v["metadata"] = serde_json::json!({
        "title": t.title,
        "agent": t.agent,
        "space": t.space,
        "chat": t.id,
        "exported": t.exported,
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Transcript {
        let mut t = new(
            "fig",
            "claude",
            "Claude",
            "4a1f0c2e-1111-4222-8333-444455556666",
        );
        t.title = "Check the disks!".into();
        t.messages = vec![
            Message {
                role: "user".into(),
                text: "check the disks".into(),
                by: Some("alice".into()),
                ..Message::default()
            },
            Message {
                role: "assistant".into(),
                text: "Looking.".into(),
                ..Message::default()
            },
            Message {
                role: "tool".into(),
                kind: "tool".into(),
                name: "Bash".into(),
                text: "df -h".into(),
                output: "/dev/sda1 50% ```".into(),
                ..Message::default()
            },
            Message {
                role: "assistant".into(),
                text: "Disks are **fine** <b>".into(),
                ..Message::default()
            },
        ];
        t
    }

    #[test]
    fn claude_results_join_their_use() {
        let item = |kind: &str, text: &str, id: Option<&str>| crate::chat::Item {
            kind: kind.into(),
            text: text.into(),
            name: (kind == "tool").then(|| "Bash".to_string()),
            id: id.map(String::from),
            summary: if kind == "tool" {
                "df -h".into()
            } else {
                String::new()
            },
            error: kind == "result",
            lang: String::new(),
            by: None,
        };
        let m = from_claude(vec![
            item("user", "hi", None),
            item("tool", "df -h", Some("t1")),
            item("result", "out", Some("t1")),
            item("result", "stray", Some("t9")),
        ]);
        assert_eq!(m.len(), 3);
        assert_eq!((m[1].name.as_str(), m[1].text.as_str()), ("Bash", "df -h"));
        assert_eq!((m[1].output.as_str(), m[1].error), ("out", true));
        assert_eq!(m[1].status, "failed");
        assert_eq!(
            (m[2].kind.as_str(), m[2].output.as_str()),
            ("result", "stray")
        );
    }

    #[test]
    fn formats() {
        let t = sample();
        let md = render(&t, "md").unwrap();
        assert!(md.starts_with("# Check the disks!\n"));
        assert!(md.contains("## You (alice)\n\ncheck the disks\n"));
        assert!(md.contains("**Bash**: `df -h`"));
        // A fence longer than the backticks inside.
        assert!(md.contains("````\n/dev/sda1 50% ```\n````"));
        let h = render(&t, "html").unwrap();
        assert!(h.contains("<strong>fine</strong> &lt;b&gt;"));
        assert!(!h.contains("<b>\""));
        let o: serde_json::Value = serde_json::from_str(&render(&t, "openai").unwrap()).unwrap();
        assert_eq!(o["messages"].as_array().unwrap().len(), 2);
        assert_eq!(
            o["messages"][1]["content"],
            "Looking.\n\nDisks are **fine** <b>"
        );
        let j: Transcript = serde_json::from_str(&render(&t, "json").unwrap()).unwrap();
        assert_eq!(j, t);
        assert!(render(&t, "pdf").is_err());
        assert_eq!(file_name(&t, "md"), "fig-check-the-disks-4a1f0c2e.md");
        assert_eq!(
            file_name(&t, "openai"),
            "fig-check-the-disks-4a1f0c2e.openai.json"
        );
    }

    #[test]
    fn bridge_items() {
        let it = |kind: &str, text: &str, detail: &str| crate::bridge::Item {
            kind: kind.into(),
            text: text.into(),
            detail: detail.into(),
            ..crate::bridge::Item::default()
        };
        let mut cmd = it("command", "ssh t1 uptime", "up 3 days");
        cmd.exit = Some(1);
        let m = from_bridge(vec![
            it("user", "hi", ""),
            it("agent", "ok", ""),
            cmd,
            it("reasoning", "hmm", ""),
        ]);
        assert_eq!(m[1].role, "assistant");
        assert_eq!(
            (m[2].role.as_str(), m[2].output.as_str(), m[2].error),
            ("tool", "up 3 days", true)
        );
        assert_eq!(
            (m[3].role.as_str(), m[3].kind.as_str()),
            ("assistant", "reasoning")
        );
    }
}
