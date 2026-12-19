//! Codex chats, on the hub's side.
//!
//! A Codex space runs `codex app-server` behind a small bridge
//! (`thorn _codex`, see codex_bridge.rs) in its tmux pane, as the space
//! user. The bridge keeps the one connection to Codex: it starts chats
//! (Codex calls them threads), sends messages, holds what Codex asks to be
//! approved until someone answers, and reads a chat's history. The hub
//! reaches it over a Unix socket in the space's runtime directory, one
//! request per connection: a line of JSON there and back.
//!
//! The bridge runs as the space user, so what it says is the space's word:
//! the hub reads it into the types below (bounded in size), shows it
//! escaped, and records what people send in the space's activity log, which
//! the space cannot write.

use crate::{ctx, paths, sys};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// The longest message kept, and of a command's output or a diff.
const MAX_TEXT: usize = 40_000;
const MAX_OUTPUT: usize = 8_000;
const MAX_DIFF: usize = 30_000;
/// The longest answer read from the bridge.
const MAX_REPLY: u64 = 16 << 20;
/// The longest message sent to Codex.
pub const MAX_MESSAGE: usize = 100_000;

/// One thing said or done in a chat.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Item {
    /// "user", "agent" (Markdown), "reasoning", "plan", "command",
    /// "files", "tool", "search", "error", "note".
    pub kind: String,
    #[serde(default)]
    pub id: String,
    /// The message; a command line; the files changed ("update path").
    #[serde(default)]
    pub text: String,
    /// A command's output; the diffs; a tool's input and result.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// "inProgress", "completed", "failed", "declined" (commands, files,
    /// tools).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i64>,
    /// Who sent a message from the hub (set by the hub, from its log).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// Files that came with a message: those added on the hub by their path
    /// (.uploads/…), others by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// What goes with a message besides its text: files saved for the space
/// (paths from `upload`), and the model and effort from here on in the
/// chat (empty: as it is).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct With {
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
}

/// A model Codex offers.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Model {
    /// What to ask for ("gpt-…").
    pub id: String,
    /// Its name to show.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub default: bool,
    /// The reasoning efforts it takes, and the one it uses unless told.
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default)]
    pub default_effort: String,
    /// It takes pictures.
    #[serde(default)]
    pub images: bool,
}

/// How a file sent with a message reads to Codex, when it is not a
/// picture shown to the model: the model opens it from the space.
pub fn file_note(path: &str) -> String {
    format!("[file: {path}]")
}

/// The file in a `file_note`.
fn file_of_note(text: &str) -> Option<&str> {
    text.strip_prefix("[file: ")?
        .strip_suffix(']')
        .filter(|p| p.starts_with(".uploads/") && !p.contains('\n'))
}

/// A path `upload` gave: in .uploads, nothing climbing out of it.
pub fn upload_ok(path: &str) -> bool {
    path.strip_prefix(".uploads/").is_some_and(|f| {
        !f.is_empty()
            && f.len() <= 400
            && !f.starts_with('.')
            && f.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
    })
}

/// Whether a file is a picture the model can be shown, by its name.
pub fn is_picture(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|e| p.ends_with(e))
}

/// The type of a picture `is_picture` takes.
pub fn picture_type(path: &str) -> &'static str {
    let p = path.to_ascii_lowercase();
    if p.ends_with(".png") {
        "image/png"
    } else if p.ends_with(".gif") {
        "image/gif"
    } else if p.ends_with(".webp") {
        "image/webp"
    } else {
        "image/jpeg"
    }
}

/// Saved as <yyyymmdd>-<hhmmss>-<name>: the length of what comes before
/// the name.
fn stamp_len(f: &str) -> usize {
    let b = f.as_bytes();
    let stamped = b.len() > 16
        && b[8] == b'-'
        && b[15] == b'-'
        && b[..15]
            .iter()
            .enumerate()
            .all(|(i, c)| i == 8 || c.is_ascii_digit());
    if stamped {
        16
    } else {
        0
    }
}

/// A message's file as people named it: no folder, no time.
pub fn shown_name(path: &str) -> &str {
    let f = path.rsplit('/').next().unwrap_or(path);
    &f[stamp_len(f)..]
}

/// The name in .uploads of a message's picture, if it is one added on the
/// hub (older chats of ACP agents keep only that name).
pub fn picture_of(file: &str) -> Option<&str> {
    let f = match file.strip_prefix(".uploads/") {
        Some(f) => f,
        None if stamp_len(file) > 0 => file,
        None => return None,
    };
    (is_picture(f) && upload_ok(&format!(".uploads/{f}"))).then_some(f)
}

/// Something Codex waits on an answer for.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Ask {
    /// The bridge's number for it.
    pub key: u64,
    /// "command" (run this?), "files" (change these files?), "permissions"
    /// (more access?), "question" (questions to answer).
    pub kind: String,
    /// The command; the reason given.
    #[serde(default)]
    pub text: String,
    /// Where the command runs; the files and their diffs; the access asked
    /// for.
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Question {
    pub id: String,
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub question: String,
    /// (label, what it means).
    #[serde(default)]
    pub options: Vec<(String, String)>,
    /// A free answer is welcome too.
    #[serde(default)]
    pub other: bool,
    #[serde(default)]
    pub secret: bool,
}

/// A chat in the list.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Chat {
    pub id: String,
    /// Its name, else the start of its first message.
    pub title: String,
    /// Unix seconds.
    #[serde(default)]
    pub created: u64,
    #[serde(default)]
    pub updated: u64,
    /// "working", "waiting" (on an answer), "error", or "" (idle).
    #[serde(default)]
    pub state: String,
}

/// A chat's latest part.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Feed {
    /// Changes whenever something in the chat does (0: not known to the
    /// bridge since it started).
    pub version: u64,
    /// Nothing changed since the version asked about: the rest is empty.
    #[serde(default)]
    pub same: bool,
    #[serde(default)]
    pub title: String,
    /// As in `Chat::state`.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub items: Vec<Item>,
    /// Earlier turns were left out.
    #[serde(default)]
    pub more: bool,
    #[serde(default)]
    pub asks: Vec<Ask>,
    /// Codex retrying, or the last error.
    #[serde(default)]
    pub notice: String,
    #[serde(default)]
    pub model: String,
    /// The reasoning effort the chat uses.
    #[serde(default)]
    pub effort: String,
    /// How far the account asking may go with the space (set by the API).
    #[serde(default)]
    pub level: Option<crate::state::Level>,
    /// The agent's name to show, "Codex", "Antigravity" (set by the hub).
    #[serde(default)]
    pub who: String,
    /// Which agent of the space it is ("codex", "antigravity"; set by the
    /// hub): its chats' address on the web.
    #[serde(default)]
    pub agent: String,
    /// Messages waiting for the turn under way to end, next first.
    #[serde(default)]
    pub queued: Vec<Queued>,
    /// They wait for a person to send them on (after a stop or an error).
    #[serde(default)]
    pub held: bool,
}

/// A message waiting its turn in a chat.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Queued {
    /// The bridge's number for it.
    pub key: u64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub with: With,
}

/// A chat id: Codex makes UUIDs; ACP agents their own session ids, taken
/// when they are short, plain, and safe as a file name.
pub fn id_ok(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The start of a chat id, to show.
pub fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

pub fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… ({} more characters)", &s[..end], s.len() - end)
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// The text of a user message's parts.
/// A message's text, and the files that came with it.
fn user_text(content: &Value) -> (String, Vec<String>) {
    let mut parts = Vec::new();
    let mut files = Vec::new();
    let name = |p: &str| -> String {
        let f = p.rsplit('/').next().unwrap_or(p);
        let up = format!(".uploads/{f}");
        if p.ends_with(&up) && upload_ok(&up) {
            up
        } else {
            clip(f, 200)
        }
    };
    for c in content.as_array().into_iter().flatten() {
        match c["type"].as_str().unwrap_or("") {
            "text" => {
                let t = s(&c["text"]);
                match file_of_note(t.trim()) {
                    Some(p) => files.push(name(p)),
                    None => parts.push(t),
                }
            }
            "localImage" => files.push(name(&s(&c["path"]))),
            "image" => files.push("picture".into()),
            "mention" | "skill" => parts.push(format!("@{}", s(&c["name"]))),
            _ => {}
        }
    }
    (parts.join("\n"), files)
}

/// The files of a file change: ("update path", the diffs).
fn changes(v: &Value) -> (String, String) {
    let mut list = Vec::new();
    let mut diffs = String::new();
    for c in v.as_array().into_iter().flatten() {
        let kind = c["kind"]["type"]
            .as_str()
            .or_else(|| c["kind"].as_str())
            .unwrap_or("update");
        let path = s(&c["path"]);
        let to = c["kind"]["move_path"].as_str().unwrap_or("");
        if to.is_empty() {
            list.push(format!("{kind} {path}"));
        } else {
            list.push(format!("{kind} {path} → {to}"));
        }
        diffs.push_str(&format!("--- {path}\n{}\n", s(&c["diff"])));
    }
    (list.join("\n"), clip(&diffs, MAX_DIFF))
}

/// One of Codex's thread items, as an item here (None: nothing to show).
pub fn item(v: &Value) -> Option<Item> {
    let id = s(&v["id"]);
    let mut it = Item {
        id,
        status: s(&v["status"]),
        ..Default::default()
    };
    match v["type"].as_str().unwrap_or("") {
        "userMessage" => {
            it.kind = "user".into();
            let (text, files) = user_text(&v["content"]);
            it.text = clip(&text, MAX_TEXT);
            it.files = files.into_iter().take(20).collect();
        }
        "agentMessage" => {
            it.kind = "agent".into();
            it.text = clip(&s(&v["text"]), MAX_TEXT);
        }
        "reasoning" => {
            let parts: Vec<String> = v["summary"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect();
            if parts.is_empty() {
                return None;
            }
            it.kind = "reasoning".into();
            it.text = clip(&parts.join("\n\n"), MAX_TEXT);
        }
        "plan" => {
            it.kind = "plan".into();
            it.text = clip(&s(&v["text"]), MAX_TEXT);
        }
        "commandExecution" => {
            it.kind = "command".into();
            it.text = clip(&unwrap_shell(&s(&v["command"])), MAX_OUTPUT);
            it.detail = tail(&s(&v["aggregatedOutput"]), MAX_OUTPUT);
            it.exit = v["exitCode"].as_i64();
        }
        "fileChange" => {
            it.kind = "files".into();
            (it.text, it.detail) = changes(&v["changes"]);
        }
        "mcpToolCall" => {
            it.kind = "tool".into();
            it.text = format!("{}.{}", s(&v["server"]), s(&v["tool"]));
            let mut d = format!("{}\n", v["arguments"]);
            if let Some(e) = v["error"]["message"].as_str() {
                d.push_str(&format!("\nerror: {e}"));
            } else if !v["result"].is_null() {
                d.push_str(&format!("\n{}", v["result"]["content"]));
            }
            it.detail = clip(&d, MAX_OUTPUT);
        }
        "dynamicToolCall" => {
            it.kind = "tool".into();
            it.text = s(&v["tool"]);
            it.detail = clip(&v["arguments"].to_string(), MAX_OUTPUT);
        }
        "webSearch" => {
            it.kind = "search".into();
            it.text = s(&v["query"]);
            if it.text.is_empty() {
                it.text = s(&v["action"]["url"]);
            }
        }
        "imageView" => {
            it.kind = "note".into();
            it.text = format!("looked at the image {}", s(&v["path"]));
        }
        "imageGeneration" => {
            it.kind = "note".into();
            it.text = format!("made an image {}", s(&v["savedPath"]));
        }
        "contextCompaction" => {
            it.kind = "note".into();
            it.text = "Codex summed up the chat so far to make room".into();
        }
        "enteredReviewMode" => {
            it.kind = "note".into();
            it.text = "review started".into();
        }
        "exitedReviewMode" => {
            it.kind = "agent".into();
            it.text = clip(&s(&v["review"]), MAX_TEXT);
        }
        "collabAgentToolCall" | "subAgentActivity" => {
            it.kind = "note".into();
            it.text = "a helper agent was at work".into();
        }
        _ => return None,
    }
    Some(it)
}

/// `/bin/bash -lc 'SCRIPT'` (how Codex shows the commands it runs) as
/// SCRIPT; anything else as it is.
pub fn unwrap_shell(cmd: &str) -> String {
    let shells = [
        "/bin/bash -lc ",
        "bash -lc ",
        "/usr/bin/bash -lc ",
        "/bin/sh -c ",
        "sh -c ",
        "/bin/zsh -lc ",
    ];
    let Some(rest) = shells.iter().find_map(|p| cmd.strip_prefix(p)) else {
        return cmd.to_string();
    };
    // Single-quoted parts and \' between them: 'it'\''s' is it's.
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => loop {
                match chars.next() {
                    Some('\'') => break,
                    Some(c) => out.push(c),
                    None => return cmd.to_string(),
                }
            },
            '\\' => match chars.next() {
                Some(c) => out.push(c),
                None => return cmd.to_string(),
            },
            // Double quotes, as long as nothing in them expands.
            '"' => loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some(c @ ('$' | '`' | '"' | '\\')) => out.push(c),
                        Some('\n') => {}
                        Some(c) => {
                            out.push('\\');
                            out.push(c);
                        }
                        None => return cmd.to_string(),
                    },
                    Some('$' | '`') | None => return cmd.to_string(),
                    Some(c) => out.push(c),
                }
            },
            '$' | '`' => return cmd.to_string(),
            c if c.is_whitespace() => return cmd.to_string(),
            c => out.push(c),
        }
    }
    out
}

/// The end of a long output, where the outcome is.
fn tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("… ({start} characters before)\n{}", &s[start..])
}

/// A turn's items, and how it ended if not well.
pub fn turn_items(turn: &Value, out: &mut Vec<Item>) {
    for v in turn["items"].as_array().into_iter().flatten() {
        if let Some(it) = item(v) {
            out.push(it);
        }
    }
    match turn["status"].as_str().unwrap_or("") {
        "failed" => out.push(Item {
            kind: "error".into(),
            id: format!("{}-end", s(&turn["id"])),
            text: clip(
                turn["error"]["message"]
                    .as_str()
                    .unwrap_or("this turn failed"),
                MAX_OUTPUT,
            ),
            ..Default::default()
        }),
        "interrupted" => out.push(Item {
            kind: "note".into(),
            id: format!("{}-end", s(&turn["id"])),
            text: "stopped".into(),
            ..Default::default()
        }),
        _ => {}
    }
}

// ------------------------------------------------------------ the hub side

/// Connects to the space's bridge: the socket must be a socket of the
/// space user's, reached without following a link it may have put there.
fn connect(key: &str) -> Result<UnixStream> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let path = paths::codex_socket(key);
    let user = paths::unix_user(key);
    let uid = sys::lookup_user(&user)
        .with_context(|| format!("user {user} is missing"))?
        .uid;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a valid C string; the fd is owned by the File below.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        bail!("its agent is not running in this space: start the space");
    }
    // SAFETY: fd was just opened and is not owned elsewhere.
    let f = unsafe { std::fs::File::from_raw_fd(fd) };
    let m = f.metadata()?;
    if !m.file_type().is_socket() || m.uid() != uid {
        bail!("{} is not the space's own socket", path.display());
    }
    let stream = UnixStream::connect(format!("/proc/self/fd/{}", f.as_raw_fd()))
        .map_err(|_| anyhow::anyhow!("its agent is not running in this space: start the space"))?;
    Ok(stream)
}

/// One request to the space's bridge.
pub fn call(key: &str, req: Value, wait: Duration) -> Result<Value> {
    let mut stream = connect(key)?;
    stream.set_read_timeout(Some(wait))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut line = req.to_string();
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    // The bridge runs as the space's user: it gets `wait` for its whole
    // answer, not for each byte of it.
    let deadline = std::time::Instant::now() + wait;
    let mut reply = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            bail!("no answer from the space's bridge in time");
        }
        stream.set_read_timeout(Some(left))?;
        let n = stream
            .read(&mut buf)
            .context("no answer from the space's bridge")?;
        if n == 0 {
            break;
        }
        reply.extend_from_slice(&buf[..n]);
        if reply.contains(&b'\n') {
            break;
        }
        if reply.len() as u64 > MAX_REPLY {
            bail!("the space's bridge answered too much");
        }
    }
    let line = reply.split(|b| *b == b'\n').next().unwrap_or_default();
    let v: Value =
        serde_json::from_slice(line).context("an answer from the bridge that is not JSON")?;
    if let Some(e) = v["error"].as_str() {
        bail!("{e}");
    }
    Ok(v["ok"].clone())
}

/// After an update a space's bridge still runs the thorn it started
/// with, which may not know what the hub now asks of it (choosing the
/// model, files): restart it, once none of its chats is working or
/// waiting on an answer. Every minute, from the tick.
pub fn tick(state: &crate::state::State) {
    let ours = env!("CARGO_PKG_VERSION");
    let Ok((cfg, _)) = ctx::read_only() else {
        return;
    };
    for (name, _, r) in state.runs() {
        if !cfg.bridged(&r.agent) {
            continue;
        }
        let old = match call(&r.key, json!({"op": "version"}), Duration::from_secs(5)) {
            Ok(v) => v["version"].as_str() != Some(ours),
            // Bridges from before v0.20 do not know the question.
            Err(e) => e.to_string().starts_with("unknown request"),
        };
        if !old {
            continue;
        }
        let busy = match call(&r.key, json!({"op": "list"}), QUICK) {
            Ok(v) => serde_json::from_value::<Vec<Chat>>(v).map_or(true, |l| {
                l.iter()
                    .any(|c| matches!(c.state.as_str(), "working" | "waiting"))
            }),
            Err(_) => true,
        };
        if busy {
            continue;
        }
        match sys::systemctl(&["try-restart", &paths::space_unit(&r.key)]) {
            Ok(()) => println!("bridge: restarted space {name} on thorn {ours}"),
            Err(e) => eprintln!("bridge: restarting space {name}: {e:#}"),
        }
    }
}

/// A space, and which of its agents behind a bridge is meant (None: the
/// only one it has).
#[derive(Debug, Clone, Copy)]
pub struct At<'a> {
    pub space: &'a str,
    pub agent: Option<&'a str>,
}

impl<'a> At<'a> {
    pub fn new(space: &'a str, agent: Option<&'a str>) -> At<'a> {
        At { space, agent }
    }
}

/// The agent meant, behind its bridge. `key` names the space's activity
/// log; `run` is that agent, whose bridge is asked.
struct Target {
    key: String,
    run: crate::state::Run,
}

impl Target {
    /// The agent's name, to show ("Codex", "Antigravity").
    fn who(&self) -> String {
        crate::config::agent_title(&self.run.agent)
    }
}

/// Which of a space's bridged agents is meant. `strict`: the one named or
/// none. Otherwise "codex" also finds the only one of a space without
/// Codex: pages and links from before each agent had an address of its own
/// say "codex" for all of them.
fn pick(bridged: &[&str], agent: Option<&str>, strict: bool) -> std::result::Result<usize, String> {
    let names = || bridged.join(", ");
    match agent {
        Some(a) => match bridged.iter().position(|b| *b == a) {
            Some(i) => Ok(i),
            None if !strict && a == crate::config::CODEX && bridged.len() == 1 => Ok(0),
            None => Err(format!("has no {a} with chats on the hub")),
        },
        None => match bridged.len() {
            1 => Ok(0),
            0 => Err("has no agent whose chats are on the hub".into()),
            _ => Err(format!(
                "has several agents whose chats are on the hub ({}): say which",
                names()
            )),
        },
    }
}

fn find(at: At, strict: bool) -> Result<Target> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    let s = state.space(at.space)?;
    let runs: Vec<_> = s.agents.iter().filter(|r| cfg.bridged(&r.agent)).collect();
    let names: Vec<&str> = runs.iter().map(|r| r.agent.as_str()).collect();
    match pick(&names, at.agent, strict) {
        Ok(i) => Ok(Target {
            key: s.key.clone(),
            run: runs[i].clone(),
        }),
        Err(why) => bail!("space {} {why} (it runs {})", at.space, s.agents_text()),
    }
}

fn space(at: At) -> Result<Target> {
    find(at, false)
}

/// The agent whose chats a command is about: `want` (the command's own, as
/// in `thorn codex`) where the space has it, else the only one it has.
pub fn prefer(space: &str, want: &str) -> Result<String> {
    if let Ok(t) = find(At::new(space, Some(want)), true) {
        return Ok(t.run.agent);
    }
    Ok(find(At::new(space, None), true)?.run.agent)
}

const QUICK: Duration = Duration::from_secs(20);
const SLOW: Duration = Duration::from_secs(90);

fn check_message(text: &str) -> Result<&str> {
    let text = text.trim_end();
    if text.trim().is_empty() {
        bail!("nothing to send");
    }
    if text.len() > MAX_MESSAGE {
        bail!("that message is too long");
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        bail!("the message holds control characters");
    }
    Ok(text)
}

fn check_id(id: &str) -> Result<()> {
    if !id_ok(id) {
        bail!("no such chat: {id}");
    }
    Ok(())
}

/// A space's chats, latest first; `archived`: the archived ones instead.
pub fn chats(at: At, archived: bool) -> Result<Vec<Chat>> {
    let s = space(at)?;
    // A bridge from before v0.33 would answer with the chats in the list:
    // it runs on until its chats rest (see tick).
    if archived {
        let v = call(&s.run.key, json!({"op": "version"}), QUICK);
        if !v.is_ok_and(|v| v["version"].as_str() == Some(env!("CARGO_PKG_VERSION"))) {
            bail!(
                "{} still runs the version before the update: its archived chats show once its chats rest",
                s.who()
            );
        }
    }
    Ok(serde_json::from_value(call(
        &s.run.key,
        json!({"op": "list", "archived": archived}),
        QUICK,
    )?)?)
}

/// A chat's latest `turns` turns (with who sent each message from the
/// hub), unless nothing changed since `since`.
pub fn feed(at: At, id: &str, since: u64, turns: u32) -> Result<Feed> {
    check_id(id)?;
    let s = space(at)?;
    let v = call(
        &s.run.key,
        json!({"op": "feed", "id": id, "since": since, "turns": turns.clamp(1, 500)}),
        QUICK,
    )?;
    let mut f: Feed = serde_json::from_value(v)?;
    f.who = s.who();
    f.agent = s.run.agent.clone();
    if f.items.iter().any(|i| i.kind == "user") {
        let mut sent = crate::activity::sent_to(&s.key, id);
        for it in f.items.iter_mut().filter(|i| i.kind == "user") {
            if let Some(at) = sent.iter().position(|(_, m)| m.trim() == it.text.trim()) {
                it.by = Some(sent.remove(at).0);
            }
        }
    }
    Ok(f)
}

/// Checks what goes with a message: files `upload` saved, a model and
/// effort Codex could name.
fn check_with(with: &With) -> Result<()> {
    if with.files.len() > 20 {
        bail!("up to 20 files a message");
    }
    if let Some(f) = with.files.iter().find(|f| !upload_ok(f)) {
        bail!("not a file added here: {f}");
    }
    // The bridge takes only those the agent offers.
    let word = |w: &str| w.len() <= 200 && !w.chars().any(char::is_control);
    if !word(with.model.as_str()) || !word(with.effort.as_str()) {
        bail!("no such model or effort");
    }
    Ok(())
}

/// The message to send: its text (may be empty when files come with it).
fn check_text<'a>(text: &'a str, with: &With) -> Result<&'a str> {
    if text.trim().is_empty() && !with.files.is_empty() {
        return Ok("");
    }
    check_message(text)
}

/// What the log says of a message's files and model.
fn with_note(with: &With) -> String {
    let mut note = Vec::new();
    if !with.files.is_empty() {
        note.push(format!("added {}", with.files.join(", ")));
    }
    if !with.model.is_empty() || !with.effort.is_empty() {
        note.push(format!(
            "model {}{}",
            if with.model.is_empty() {
                "as before"
            } else {
                &with.model
            },
            if with.effort.is_empty() {
                String::new()
            } else {
                format!(", effort {}", with.effort)
            }
        ));
    }
    note.join("; ")
}

/// Starts a chat with its first message; its id.
/// Starts a chat with its first message; `title`, if not empty, names it
/// (else Codex does).
pub fn new(at: At, text: &str, with: &With, title: &str, by: &str) -> Result<String> {
    check_with(with)?;
    let text = check_text(text, with)?;
    let title = title.trim();
    if !title.is_empty() {
        check_title(title)?;
    }
    let s = find(at, true)?;
    let v = call(
        &s.run.key,
        json!({"op": "new", "text": text, "with": with}),
        SLOW,
    )?;
    let id = v["id"].as_str().unwrap_or("").to_string();
    check_id(&id)?;
    crate::activity::record(&s.key, &id, by, text, &with_note(with))?;
    if !title.is_empty() {
        // The chat is there either way: a name that did not take is no
        // reason to lose it.
        if let Err(e) = rename(at, &id, title) {
            eprintln!("{}: naming chat {id}: {e:#}", at.space);
        }
    }
    Ok(id)
}

fn check_title(title: &str) -> Result<()> {
    if title.is_empty() || title.chars().count() > 100 || title.chars().any(char::is_control) {
        bail!("a chat name is 1 to 100 characters, on one line");
    }
    Ok(())
}

/// Sends a message: a new turn; or, while the agent works, more for the
/// turn it is on (Codex) or the next once that ends (the others): then
/// true, it is queued.
pub fn send(at: At, id: &str, text: &str, with: &With, by: &str) -> Result<bool> {
    check_id(id)?;
    check_with(with)?;
    let text = check_text(text, with)?;
    let s = space(at)?;
    let v = call(
        &s.run.key,
        json!({"op": "send", "id": id, "text": text, "with": with}),
        SLOW,
    )?;
    crate::activity::record(&s.key, id, by, text, &with_note(with))?;
    Ok(v["queued"].as_bool().unwrap_or(false))
}

/// Sends the messages held in a chat's queue on.
pub fn resume(at: At, id: &str, by: &str) -> Result<()> {
    check_id(id)?;
    let s = space(at)?;
    call(&s.run.key, json!({"op": "resume", "id": id}), QUICK)?;
    crate::activity::record(&s.key, id, by, "", "sent the queued messages on")?;
    Ok(())
}

/// Takes a message out of a chat's queue.
pub fn unqueue(at: At, id: &str, key: u64, by: &str) -> Result<()> {
    check_id(id)?;
    let s = space(at)?;
    call(
        &s.run.key,
        json!({"op": "unqueue", "id": id, "key": key}),
        QUICK,
    )?;
    crate::activity::record(&s.key, id, by, "", "took a queued message back")?;
    Ok(())
}

/// Saves a file for the space's chats, as the space's user, in .uploads
/// in its folder: the path to send with a message.
pub fn upload(at: At, filename: &str, data: &[u8], by: &str) -> Result<String> {
    let s = space(at)?;
    let rel = crate::chat::save_upload(&s.run, filename, data)?;
    crate::activity::record(&s.key, "", by, "", &format!("added the file {rel}"))?;
    Ok(rel)
}

/// The models Codex offers (what the bridge read from it, bounded).
pub fn models(at: At) -> Result<Vec<Model>> {
    let s = space(at)?;
    let mut list: Vec<Model> =
        serde_json::from_value(call(&s.run.key, json!({"op": "models"}), SLOW)?)?;
    list.truncate(100);
    for m in &mut list {
        m.id = clip(&m.id, 200);
        m.name = clip(&m.name, 80);
        m.efforts.truncate(12);
        for e in &mut m.efforts {
            *e = clip(e, 40);
        }
        m.default_effort = clip(&m.default_effort, 40);
    }
    Ok(list)
}

pub fn stop(at: At, id: &str, by: &str) -> Result<()> {
    check_id(id)?;
    let s = space(at)?;
    call(&s.run.key, json!({"op": "stop", "id": id}), QUICK)?;
    crate::activity::record(&s.key, id, by, "", &format!("stopped {}", s.who()))?;
    Ok(())
}

/// Answers what Codex asked: "accept", "session" (and the same again in
/// this chat), "decline" (Codex goes on without it), "cancel" (and stop);
/// for questions, `answers` by question id.
pub fn answer(
    at: At,
    id: &str,
    ask: u64,
    decision: &str,
    answers: &std::collections::BTreeMap<String, String>,
    by: &str,
) -> Result<()> {
    check_id(id)?;
    if !matches!(decision, "accept" | "session" | "decline" | "cancel") {
        bail!("answer accept, session, decline or cancel");
    }
    let s = space(at)?;
    call(
        &s.run.key,
        json!({"op": "answer", "id": id, "ask": ask, "decision": decision, "answers": answers}),
        QUICK,
    )?;
    let what = match decision {
        "accept" => "allowed once",
        "session" => "allowed for this chat",
        "decline" => "declined",
        _ => "declined and stopped",
    };
    crate::activity::record(&s.key, id, by, "", &format!("{} asked: {what}", s.who()))?;
    Ok(())
}

pub fn rename(at: At, id: &str, title: &str) -> Result<()> {
    check_id(id)?;
    let title = title.trim();
    check_title(title)?;
    let s = space(at)?;
    call(
        &s.run.key,
        json!({"op": "name", "id": id, "name": title}),
        QUICK,
    )?;
    Ok(())
}

/// Archives a chat: Codex keeps it, out of the list.
pub fn archive(at: At, id: &str) -> Result<()> {
    check_id(id)?;
    let s = space(at)?;
    call(&s.run.key, json!({"op": "archive", "id": id}), QUICK)?;
    Ok(())
}

/// Brings an archived chat back into the list.
pub fn unarchive(at: At, id: &str) -> Result<()> {
    check_id(id)?;
    let s = space(at)?;
    call(&s.run.key, json!({"op": "unarchive", "id": id}), QUICK)?;
    Ok(())
}

/// Deletes a chat: Codex removes it for good, here and in the Codex app.
pub fn delete(at: At, id: &str, by: &str) -> Result<()> {
    check_id(id)?;
    let s = space(at)?;
    call(&s.run.key, json!({"op": "delete", "id": id}), QUICK)?;
    crate::activity::record(
        &s.key,
        "",
        by,
        "",
        &format!("deleted {} chat {}", s.who(), short_id(id)),
    )?;
    Ok(())
}

/// Remote Control as the space's Codex says: whether it is on, connected,
/// and the name the Codex app lists it under.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Remote {
    pub on: bool,
    /// "disabled", "connecting", "connected" or "errored".
    pub status: String,
    pub name: String,
    /// The pairing code last asked for, while it works.
    #[serde(default)]
    pub pairing: Option<Pairing>,
}

/// A code to pair a device with, and until when it works.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Pairing {
    pub code: String,
    pub expires: i64,
    /// How many devices were paired when it was asked for.
    #[serde(default)]
    pub before: usize,
}

/// A device paired with a space's Codex.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Its kind and system ("iOS 26.1", "macOS 15.4").
    pub what: String,
    /// When it was last seen, in seconds since 1970; 0 if never.
    pub seen: u64,
}

pub fn remote(at: At) -> Result<Remote> {
    let s = space(at)?;
    let v = call(&s.run.key, json!({"op": "remote", "what": "status"}), QUICK)?;
    Ok(Remote {
        on: v["on"].as_bool().unwrap_or(false),
        status: clip(v["status"].as_str().unwrap_or(""), 20),
        name: clip(v["name"].as_str().unwrap_or(""), 100),
        pairing: pairing_of(&v["pairing"]),
    })
}

/// A pairing code as the bridge gave it, if it looks like one.
fn pairing_of(v: &Value) -> Option<Pairing> {
    let code = v["code"].as_str().unwrap_or("");
    if code.is_empty()
        || code.len() > 40
        || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    Some(Pairing {
        code: code.to_string(),
        expires: v["expires"].as_i64().unwrap_or(0),
        before: v["before"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0),
    })
}

/// A short-lived code that pairs a device's Codex app with the space.
pub fn pair(at: At, by: &str) -> Result<Pairing> {
    let s = space(at)?;
    let v = call(&s.run.key, json!({"op": "remote", "what": "pair"}), QUICK)?;
    let Some(p) = pairing_of(&v) else {
        bail!("Codex gave no pairing code");
    };
    crate::activity::record(
        &s.key,
        "",
        by,
        "",
        "asked for a code to pair a device with the Codex app",
    )?;
    Ok(p)
}

pub fn devices(at: At) -> Result<Vec<Device>> {
    let s = space(at)?;
    let v = call(
        &s.run.key,
        json!({"op": "remote", "what": "devices"}),
        QUICK,
    )?;
    let text = |x: &Value| clip(x.as_str().unwrap_or(""), 80);
    Ok(v.as_array()
        .map(|a| {
            a.iter()
                .take(50)
                .map(|d| {
                    let what: Vec<String> = [&d["platform"], &d["osVersion"], &d["deviceModel"]]
                        .iter()
                        .map(|x| text(x))
                        .filter(|x| !x.is_empty())
                        .collect();
                    let id = text(&d["clientId"]);
                    Device {
                        name: match text(&d["displayName"]) {
                            n if n.is_empty() => id.chars().take(12).collect(),
                            n => n,
                        },
                        id,
                        what: what.join(" "),
                        seen: d["lastSeenAt"]
                            .as_i64()
                            .map(|t| if t > 100_000_000_000 { t / 1000 } else { t })
                            .and_then(|t| u64::try_from(t).ok())
                            .unwrap_or(0),
                    }
                })
                .filter(|d| !d.id.is_empty())
                .collect()
        })
        .unwrap_or_default())
}

/// Removes a paired device: it can no longer reach the space.
pub fn unpair(at: At, device: &str, by: &str) -> Result<()> {
    if device.is_empty()
        || device.len() > 200
        || !device
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
    {
        bail!("no such device: {device}");
    }
    let s = space(at)?;
    call(
        &s.run.key,
        json!({"op": "remote", "what": "unpair", "client": device}),
        QUICK,
    )?;
    crate::activity::record(
        &s.key,
        "",
        by,
        "",
        &format!("removed device {device} from the Codex app"),
    )?;
    Ok(())
}

/// What a chat's list shows for its state.
pub fn state_label(state: &str) -> &'static str {
    match state {
        "working" => "working",
        "waiting" => "waiting for you",
        "error" => "error",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_agent() {
        let both = ["codex", "antigravity"];
        assert_eq!(pick(&both, Some("antigravity"), false), Ok(1));
        assert_eq!(pick(&both, Some("codex"), false), Ok(0));
        assert!(pick(&both, None, false).is_err());
        assert!(pick(&both, Some("claude"), false).is_err());
        // Links from before say codex for the only one there is.
        assert_eq!(pick(&["antigravity"], Some("codex"), false), Ok(0));
        assert!(pick(&["antigravity"], Some("codex"), true).is_err());
        assert_eq!(pick(&["antigravity"], None, false), Ok(0));
        assert!(pick(&[], None, false).is_err());
    }

    #[test]
    fn items_read() {
        let v = json!({"type": "userMessage", "id": "u1", "content": [
            {"type": "text", "text": "hi"}, {"type": "localImage", "path": "/x.png"}]});
        let it = item(&v).unwrap();
        assert_eq!((it.kind.as_str(), it.text.as_str()), ("user", "hi"));
        assert_eq!(it.files, vec!["x.png"]);
        let v = json!({"type": "userMessage", "id": "u2", "content": [
            {"type": "text", "text": "look"},
            {"type": "localImage", "path": "/w/.uploads/20261129-101500-shot.png"},
            {"type": "text", "text": "[file: .uploads/20261129-101501-notes.txt]"}]});
        let it = item(&v).unwrap();
        assert_eq!(it.text, "look");
        assert_eq!(
            it.files,
            vec![
                ".uploads/20261129-101500-shot.png",
                ".uploads/20261129-101501-notes.txt"
            ]
        );
        assert_eq!(shown_name(&it.files[0]), "shot.png");
        assert_eq!(picture_of(&it.files[0]), Some("20261129-101500-shot.png"));
        assert_eq!(
            picture_of("20261129-101500-shot.png"),
            Some("20261129-101500-shot.png")
        );
        assert_eq!(picture_of(&it.files[1]), None);
        assert_eq!(picture_of("shot.png"), None);
        assert_eq!(picture_of(".uploads/../x.png"), None);
        assert!(upload_ok(".uploads/20261129-101501-notes.txt"));
        assert!(!upload_ok(".uploads/../x"));
        assert!(!upload_ok("/etc/passwd"));
        assert!(!upload_ok(".uploads/a/b"));

        let v = json!({"type": "commandExecution", "id": "c1", "command": "ls -la",
            "cwd": "/w", "commandActions": [], "status": "completed",
            "aggregatedOutput": "a\nb\n", "exitCode": 0});
        let it = item(&v).unwrap();
        assert_eq!(it.kind, "command");
        assert_eq!(it.text, "ls -la");
        assert_eq!(it.detail, "a\nb\n");
        assert_eq!(it.exit, Some(0));

        let v = json!({"type": "fileChange", "id": "f1", "status": "completed", "changes": [
            {"path": "/w/a.txt", "kind": {"type": "add"}, "diff": "+x"},
            {"path": "/w/b.txt", "kind": {"type": "update", "move_path": "/w/c.txt"}, "diff": "-y\n+z"}]});
        let it = item(&v).unwrap();
        assert_eq!(it.text, "add /w/a.txt\nupdate /w/b.txt → /w/c.txt");
        assert!(it.detail.contains("--- /w/b.txt\n-y\n+z"));

        assert!(item(&json!({"type": "reasoning", "id": "r", "summary": []})).is_none());
        assert!(item(&json!({"type": "somethingNew", "id": "n"})).is_none());
    }

    #[test]
    fn turn_endings() {
        let mut out = Vec::new();
        turn_items(
            &json!({"id": "t1", "status": "failed", "error": {"message": "401"}, "items": [
                {"type": "agentMessage", "id": "a", "text": "**hi**"}]}),
            &mut out,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].kind, "agent");
        assert_eq!(
            (out[1].kind.as_str(), out[1].text.as_str()),
            ("error", "401")
        );
        out.clear();
        turn_items(
            &json!({"id": "t2", "status": "interrupted", "items": []}),
            &mut out,
        );
        assert_eq!(out[0].text, "stopped");
    }

    #[test]
    fn long_output_keeps_its_end() {
        let s = "x".repeat(MAX_OUTPUT) + "THE END";
        let t = tail(&s, MAX_OUTPUT);
        assert!(t.ends_with("THE END"));
        assert!(t.starts_with("… (7 characters before)"));
    }

    #[test]
    fn shell_unwrapped() {
        assert_eq!(
            unwrap_shell("/bin/bash -lc 'touch approved.txt'"),
            "touch approved.txt"
        );
        assert_eq!(
            unwrap_shell(r"/bin/bash -lc 'echo '\''hi'\'''"),
            "echo 'hi'"
        );
        assert_eq!(unwrap_shell("/bin/bash -lc ls"), "ls");
        assert_eq!(
            unwrap_shell(r#"/bin/bash -lc "ls $HOME""#),
            r#"/bin/bash -lc "ls $HOME""#
        );
        assert_eq!(
            unwrap_shell("/bin/bash -lc 'a' 'b'"),
            "/bin/bash -lc 'a' 'b'"
        );
        assert_eq!(
            unwrap_shell(r#"/usr/bin/bash -lc "pwd && ssh h 'df -h; echo \"x\"'""#),
            r#"pwd && ssh h 'df -h; echo "x"'"#
        );
        assert_eq!(unwrap_shell("git status"), "git status");
    }

    #[test]
    fn ids() {
        assert!(id_ok("01a22171-1046-78d0-9f82-dfd478164a10"));
        // ACP agents' own ids: short and plain.
        assert!(id_ok("20251202_1"));
        assert!(id_ok("sess.42"));
        assert!(!id_ok("../../etc/passwd-0000000000000000000"));
        assert!(!id_ok(".hidden"));
        assert!(!id_ok("a/b"));
        assert!(!id_ok(""));
        assert!(!id_ok(&"a".repeat(101)));
        assert_eq!(short_id("01a22171-1046"), "01a22171");
        assert_eq!(short_id("s1"), "s1");
    }
}
