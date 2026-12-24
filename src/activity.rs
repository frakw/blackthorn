//! What each space did: every shell command its agent ran, copied by root
//! from the agent's transcripts into /var/log/blackthorn/<key>.log once a
//! minute (from `thorn _tick`).
//!
//! The transcripts belong to the space, so an agent talked into it could
//! edit or delete them; the copy belongs to root and only grows. What a
//! space writes and erases within the same minute can still be missed, and
//! a transcript that shrinks is noted as such. The machines themselves keep
//! their own record (see `remote`).

use crate::agents::Drive;
use crate::paths;
use crate::state::{now, State};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// One command a space ran.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    /// Unix seconds, from the transcript.
    pub t: u64,
    /// The chat it was in (the first 8 characters of its id).
    pub chat: String,
    /// The command line. Empty for a note.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cmd: String,
    /// Something about the record itself, such as a transcript that shrank.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// Who did it from the hub: a web account, or "hub:<user>" for the
    /// hub's command line. With `msg`: a message they typed into the chat;
    /// with `note`: a key they pressed, a file they added.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub msg: String,
    /// The agent whose transcript it came from ("claude", "codex"), in a
    /// space of several.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent: String,
}

impl Entry {
    /// The machine it ran on, when it is `ssh <host> ...`; else the hub.
    pub fn host(&self) -> Option<&str> {
        let mut w = self.cmd.split_whitespace();
        if w.next() != Some("ssh") {
            return None;
        }
        // Options that take a value (`-o BatchMode=yes`, `-p 22`).
        while let Some(a) = w.next() {
            match a.strip_prefix('-') {
                Some(o) if o.len() == 1 && "bcDEeFIiJLlmOopQRSWw".contains(o) => {
                    w.next();
                }
                Some(_) => {}
                None => return Some(a),
            }
        }
        None
    }
}

/// The longest command kept, in characters.
const CMD_MAX: usize = 4000;
/// Read at most this much of one transcript per tick.
const READ_MAX: u64 = 8 << 20;
/// A log this big is moved to <key>.log.1 (one older file is kept).
const LOG_MAX: u64 = 10 << 20;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Seen {
    /// Transcript path -> how many bytes were read.
    #[serde(default)]
    offsets: BTreeMap<String, u64>,
}

/// From `thorn _tick`: copies new commands from every Claude space's
/// transcripts. Errors are printed, not fatal.
pub fn tick(state: &State) {
    if let Err(e) = copy_all(state) {
        eprintln!("activity: {e:#}");
    }
}

fn copy_all(state: &State) -> Result<()> {
    crate::sys::mkdir(Path::new(paths::ACTIVITY_DIR), 0o700)?;
    let seen_path = Path::new(paths::ACTIVITY_SEEN_FILE);
    let mut seen: Seen = std::fs::read_to_string(seen_path)
        .ok()
        .and_then(|t| toml::from_str(&t).ok())
        .unwrap_or_default();
    let mut live = BTreeMap::new();
    // Secrets are looked for in what the chats wrote.
    let scanner = crate::secrets::Scanner::load(state, now());
    let mut leaks = Vec::new();
    for (space_name, s, r) in state.runs() {
        // Those with chats: Claude Code's transcripts, Codex's, and what
        // the ACP bridge kept.
        let kept = acp_dir(&r.key).is_dir();
        let drive = crate::agents::drive_of(&r.agent, kept);
        if drive == Drive::Command || (drive == Drive::Acp && !kept) {
            continue;
        }
        let space_name = space_name.to_string();
        let codex = drive == Drive::CodexAppServer;
        let acp = drive == Drive::Acp;
        let Ok(uid) = crate::ops::space_uid(&r.key) else {
            continue;
        };
        let files = if codex {
            codex_files(&r.key)
        } else if acp {
            acp_files(&r.key)
        } else {
            crate::ops::chat_files(&r.key)
        };
        let mut new = Vec::new();
        for (id, path) in files {
            let key = path.display().to_string();
            let from = seen.offsets.get(&key).copied().unwrap_or(0);
            match read_from(&path, from, uid) {
                Ok((text, to, shrank)) => {
                    let chat = id[..8.min(id.len())].to_string();
                    if shrank {
                        new.push(Entry {
                            t: now(),
                            chat: chat.clone(),
                            cmd: String::new(),
                            note: "transcript got shorter: something edited or replaced it; \
                                   commands it held before are in this log"
                                .into(),
                            ..Default::default()
                        });
                    }
                    new.extend(if codex {
                        codex_commands(&text, &chat)
                    } else if acp {
                        acp_commands(&text, &chat)
                    } else {
                        commands(&text, &chat)
                    });
                    if !scanner.is_empty() {
                        let found = scanner.find(&text);
                        if !found.is_empty() {
                            leaks.push((found, space_name.clone(), chat.clone()));
                        }
                    }
                    live.insert(key, to);
                }
                Err(_) => {
                    live.insert(key, from);
                }
            }
        }
        if !new.is_empty() {
            if s.agents.len() > 1 {
                for e in &mut new {
                    e.agent = r.agent.clone();
                }
            }
            append(&s.key, &new)?;
        }
    }
    // Forget transcripts that are gone.
    seen.offsets = live;
    crate::sys::write_file(seen_path, &toml::to_string(&seen)?, 0o600, None)?;
    for (found, space, chat) in leaks {
        crate::secrets::seen(&found, &space, &chat);
    }
    Ok(())
}

/// The complete lines after `from`, the offset after them, and whether the
/// file got shorter than `from` (then it is read from the start).
fn read_from(path: &Path, from: u64, uid: u32) -> Result<(String, u64, bool)> {
    let mut f = crate::sys::open_own(path, uid)?;
    let meta = f.metadata()?;
    let len = meta.len();
    let (start, shrank) = if len < from { (0, true) } else { (from, false) };
    if len == start {
        return Ok((String::new(), start, shrank));
    }
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.take(READ_MAX).read_to_end(&mut buf)?;
    // Only whole lines: the last one may still be being written.
    let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    buf.truncate(end);
    Ok((
        String::from_utf8_lossy(&buf).into_owned(),
        start + end as u64,
        shrank,
    ))
}

/// The shell commands in transcript lines.
pub fn commands(text: &str, chat: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for line in text.lines() {
        if !line.contains("\"tool_use\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["type"] != "assistant" {
            continue;
        }
        let t = v["timestamp"]
            .as_str()
            .and_then(|s| humantime::parse_rfc3339_weak(s.trim_end_matches('Z')).ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or_else(now, |d| d.as_secs());
        let Some(items) = v["message"]["content"].as_array() else {
            continue;
        };
        for it in items {
            if it["type"] != "tool_use" || it["name"] != "Bash" {
                continue;
            }
            let Some(cmd) = it["input"]["command"].as_str() else {
                continue;
            };
            let mut cmd = cmd.trim().to_string();
            if cmd.chars().count() > CMD_MAX {
                cmd = cmd.chars().take(CMD_MAX).collect::<String>() + "…";
            }
            out.push(Entry {
                t,
                chat: chat.to_string(),
                cmd,
                ..Default::default()
            });
        }
    }
    out
}

/// A Codex space's session transcripts ("rollouts"):
/// ~/.codex/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl, with the
/// thread id. Compressed ones (.jsonl.zst, made of old sessions) are not
/// read: they were read while they were written. Symbolic links are not
/// followed, and only the space's own files are listed: if ~/.codex were a
/// link to another space's, that space's files are not this one's.
pub fn codex_files(key: &str) -> Vec<(String, std::path::PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    fn walk(dir: &Path, depth: u32, uid: u32, out: &mut Vec<(String, std::path::PathBuf)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() && depth < 3 {
                walk(&p, depth + 1, uid, out);
            } else if t.is_file() && e.metadata().is_ok_and(|m| m.uid() == uid) {
                if let Some(id) = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(codex_thread_id)
                {
                    out.push((id, p));
                }
            }
        }
    }
    let Ok(uid) = crate::ops::space_uid(key) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(
        &paths::space_home(key).join(".codex/sessions"),
        0,
        uid,
        &mut out,
    );
    out
}

/// Where an ACP agent's bridge keeps its chats (see acp_bridge.rs).
fn acp_dir(key: &str) -> std::path::PathBuf {
    crate::acp_bridge::store(&paths::space_home(key))
}

/// An ACP space's chat files, `<id>.jsonl` in the bridge's folder, with
/// the chat id: only the space's own files, no links followed.
pub fn acp_files(key: &str) -> Vec<(String, std::path::PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let Ok(uid) = crate::ops::space_uid(key) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(acp_dir(key)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let Ok(t) = e.file_type() else { continue };
        if !t.is_file() || !e.metadata().is_ok_and(|m| m.uid() == uid) {
            continue;
        }
        let p = e.path();
        if let Some(id) = p
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".jsonl"))
            .filter(|id| crate::bridge::id_ok(id))
        {
            out.push((id.to_string(), p));
        }
    }
    out
}

/// The commands in an ACP chat file: its "command" items.
pub fn acp_commands(text: &str, chat: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for line in text.lines().filter(|l| l.contains("\"command\"")) {
        let Ok(l) = serde_json::from_str::<crate::acp_bridge::Line>(line) else {
            continue;
        };
        if l.item.kind != "command" {
            continue;
        }
        let mut cmd = l.item.text.trim().to_string();
        if cmd.is_empty() {
            continue;
        }
        if cmd.chars().count() > CMD_MAX {
            cmd = cmd.chars().take(CMD_MAX).collect::<String>() + "…";
        }
        out.push(Entry {
            t: l.t,
            chat: chat.to_string(),
            cmd,
            ..Default::default()
        });
    }
    out
}

/// The thread id in a rollout file's name, "rollout-2026-11-25T08-00-05-
/// <uuid>.jsonl" (or "..._<rollout id>.jsonl" after a revert).
pub fn codex_thread_id(name: &str) -> Option<String> {
    let core = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let ids = core.get(20..)?;
    let thread = ids.split('_').next()?;
    uuid::Uuid::parse_str(thread).ok()?;
    Some(thread.to_string())
}

/// The shell commands in Codex rollout lines: {"timestamp", "type":
/// "response_item", "payload": a function call (exec_command {cmd},
/// shell_command {command}, shell {command: [argv]}) or a local shell call
/// (action.command: [argv])}.
///
/// Newer Codex (0.172) also records each finished item as an event
/// ({"type": "event_msg", "payload": {"type": "item_completed", "item":
/// {"type": "CommandExecution", "command": [argv]}}}), and in its "code
/// mode" runs commands from a script, so no function call names them: when
/// the text has such events, the commands are read from those alone.
pub fn codex_commands(text: &str, chat: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let events = text.contains("\"item_completed\"");
    for line in text.lines() {
        let wanted = if events {
            line.contains("\"CommandExecution\"")
        } else {
            line.contains("\"response_item\"")
        };
        if !wanted {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let cmd = if events {
            codex_event(&v)
        } else if v["type"] == "response_item" {
            codex_call(&v["payload"])
        } else {
            None
        };
        let Some(cmd) = cmd else { continue };
        let t = v["timestamp"]
            .as_str()
            .and_then(|s| humantime::parse_rfc3339_weak(s.trim_end_matches('Z')).ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or_else(now, |d| d.as_secs());
        let mut cmd = cmd.trim().to_string();
        if cmd.chars().count() > CMD_MAX {
            cmd = cmd.chars().take(CMD_MAX).collect::<String>() + "…";
        }
        out.push(Entry {
            t,
            chat: chat.to_string(),
            cmd,
            ..Default::default()
        });
    }
    out
}

/// The command of a finished CommandExecution item event.
fn codex_event(v: &serde_json::Value) -> Option<String> {
    let p = &v["payload"];
    let item = &p["item"];
    if v["type"] != "event_msg"
        || p["type"] != "item_completed"
        || item["type"] != "CommandExecution"
    {
        return None;
    }
    match &item["command"] {
        serde_json::Value::String(s) => Some(crate::bridge::unwrap_shell(s)),
        c => argv_text(c),
    }
}

/// The command of a function call in a Codex rollout.
fn codex_call(p: &serde_json::Value) -> Option<String> {
    match p["type"].as_str() {
        Some("function_call") => {
            let args: serde_json::Value = p["arguments"]
                .as_str()
                .and_then(|a| serde_json::from_str(a).ok())
                .unwrap_or_else(|| p["arguments"].clone());
            match p["name"].as_str() {
                Some("exec_command") => args["cmd"].as_str().map(str::to_string),
                Some("shell_command") => args["command"].as_str().map(str::to_string),
                Some("shell") => argv_text(&args["command"]),
                _ => None,
            }
        }
        Some("local_shell_call") => argv_text(&p["action"]["command"]),
        _ => None,
    }
}

/// An argv as one command line: the script of `bash -lc SCRIPT` (how Codex
/// runs commands), else the words joined.
pub(crate) fn argv_text(v: &serde_json::Value) -> Option<String> {
    let a: Vec<&str> = v.as_array()?.iter().filter_map(|x| x.as_str()).collect();
    match a.as_slice() {
        [] => None,
        [sh, flag, script]
            if sh.ends_with("sh") && flag.starts_with('-') && flag.ends_with('c') =>
        {
            Some(script.to_string())
        }
        _ => Some(a.join(" ")),
    }
}

fn append(key: &str, entries: &[Entry]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = paths::activity_file(key);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    let mut text = String::new();
    for e in entries {
        text.push_str(&serde_json::to_string(e)?);
        text.push('\n');
    }
    f.write_all(text.as_bytes())?;
    Ok(())
}

/// Records what someone did in a chat from the hub: a message they sent
/// (`msg`), or something else (`note`). The chat is the first 8
/// characters of its id.
pub fn record(key: &str, chat: &str, by: &str, msg: &str, note: &str) -> Result<()> {
    append(
        key,
        &[Entry {
            t: now(),
            chat: chat[..8.min(chat.len())].to_string(),
            by: by.to_string(),
            msg: msg.chars().take(20_000).collect(),
            note: note.to_string(),
            ..Default::default()
        }],
    )
}

/// The messages sent to a chat from the hub, oldest first: (who, text).
pub fn sent_to(key: &str, chat: &str) -> Vec<(String, String)> {
    let chat = &chat[..8.min(chat.len())];
    let Ok(mut f) = std::fs::File::open(paths::activity_file(key)) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(4 << 20)));
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf)
        .lines()
        .filter(|l| l.contains("\"msg\""))
        .filter_map(|l| serde_json::from_str::<Entry>(l).ok())
        .filter(|e| e.chat == chat && !e.msg.is_empty())
        .map(|e| (e.by, e.msg))
        .collect()
}

/// The latest `limit` commands of a space, newest first.
pub fn list(name: &str, limit: usize) -> Result<Vec<Entry>> {
    crate::sys::require_root()?;
    let (_, state) = crate::ctx::read_only()?;
    let s = state.space(name)?;
    let path = paths::activity_file(&s.key);
    let mut f = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    // The end of the file holds the newest.
    let len = f.metadata()?.len();
    let tail = (limit as u64 * 600).clamp(64 << 10, 4 << 20);
    // The start may fall inside a character, so not read as UTF-8 whole.
    f.seek(SeekFrom::Start(len.saturating_sub(tail)))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let mut v: Vec<Entry> = String::from_utf8_lossy(&buf)
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str(l).ok())
        .take(limit)
        .collect();
    v.truncate(limit);
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_shell_commands() {
        let text = concat!(
            r#"{"type":"user","message":{"content":"how full is the disk?"},"timestamp":"2026-11-20T08:00:00.000Z"}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-11-20T08:00:05.120Z","message":{"content":[{"type":"text","text":"Let me look."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ssh fig 'df -h /'","description":"disk"}},{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"/etc/hosts"}}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"  uptime  "}}]}}"#,
            "\n",
            "not json \"tool_use\"\n",
        );
        let v = commands(text, "c7d81a95");
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].cmd, "ssh fig 'df -h /'");
        assert_eq!(v[0].t, 1_795_161_605);
        assert_eq!(v[0].chat, "c7d81a95");
        assert_eq!(v[0].host(), Some("fig"));
        assert_eq!(v[1].cmd, "uptime");
        assert_eq!(v[1].host(), None);
        let e = Entry {
            t: 0,
            chat: "x".into(),
            cmd: "ssh -o BatchMode=yes nas uptime".into(),
            ..Default::default()
        };
        assert_eq!(e.host(), Some("nas"));
    }

    #[test]
    fn reads_whole_lines_and_notices_shrinking() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        std::fs::write(&p, "one\ntwo\npart").unwrap();
        let me = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(&p).unwrap().uid()
        };
        assert!(
            read_from(&p, 0, me + 1).is_err(),
            "only the space's own files"
        );
        let (text, to, shrank) = read_from(&p, 0, me).unwrap();
        assert_eq!((text.as_str(), to, shrank), ("one\ntwo\n", 8, false));
        std::fs::write(&p, "one\ntwo\npartial\n").unwrap();
        let (text, to, _) = read_from(&p, 8, me).unwrap();
        assert_eq!((text.as_str(), to), ("partial\n", 16));
        std::fs::write(&p, "new\n").unwrap();
        let (text, to, shrank) = read_from(&p, 16, me).unwrap();
        assert_eq!((text.as_str(), to, shrank), ("new\n", 4, true));
        let link = dir.path().join("link.jsonl");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert!(read_from(&link, 0, me).is_err(), "links are not followed");
    }

    #[test]
    fn finds_codex_commands() {
        let text = concat!(
            r#"{"timestamp":"2026-11-25T08:00:00.000Z","type":"session_meta","payload":{"id":"x"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-25T08:00:05.120Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"ssh fig 'df -h /'\",\"yield_time_ms\":1000}","call_id":"c1"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-25T08:00:06Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"bash\",\"-lc\",\"uptime\"]}","call_id":"c2"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-25T08:00:07Z","type":"response_item","payload":{"type":"local_shell_call","call_id":"c3","status":"completed","action":{"type":"exec","command":["ls","-la"]}}}"#,
            "\n",
            r#"{"timestamp":"2026-11-25T08:00:08Z","type":"response_item","payload":{"type":"function_call","name":"shell_command","arguments":"{\"command\":\"free -m\"}","call_id":"c4"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-25T08:00:09Z","type":"response_item","payload":{"type":"function_call","name":"apply_patch","arguments":"{}","call_id":"c5"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-25T08:00:10Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"exec_command"}]}}"#,
            "\n",
        );
        let v = codex_commands(text, "0199a213");
        let cmds: Vec<&str> = v.iter().map(|e| e.cmd.as_str()).collect();
        assert_eq!(
            cmds,
            vec!["ssh fig 'df -h /'", "uptime", "ls -la", "free -m"]
        );
        assert_eq!(v[0].host(), Some("fig"));
        assert_eq!(v[0].t, 1795593605);
        assert_eq!(v[0].chat, "0199a213");
    }

    #[test]
    fn finds_codex_commands_in_events() {
        // Code mode: the command is in a script, and in the item event.
        let text = concat!(
            r#"{"timestamp":"2026-11-28T09:59:29Z","type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"tools.exec_command({cmd: \"touch a\"})"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-28T09:59:30.101Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution","id":"exec-1","command":["/bin/bash","-lc","touch approved.txt"]}}}"#,
            "\n",
            r#"{"timestamp":"2026-11-28T09:59:31Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"touch approved.txt\"}","call_id":"c1"}}"#,
            "\n",
        );
        let cmds: Vec<String> = codex_commands(text, "01a22198")
            .into_iter()
            .map(|e| e.cmd)
            .collect();
        assert_eq!(cmds, vec!["touch approved.txt"], "once, from the event");
    }

    #[test]
    fn finds_acp_commands() {
        let text = concat!(
            "{\"t\":5,\"kind\":\"user\",\"id\":\"m1\",\"text\":\"run \\\"command\\\" please\"}\n",
            "{\"t\":6,\"kind\":\"command\",\"id\":\"c1\",\"text\":\"ssh t1 uptime\",\"status\":\"completed\"}\n",
            "not json \"command\"\n"
        );
        let v = acp_commands(text, "s1");
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].t, v[0].cmd.as_str()), (6, "ssh t1 uptime"));
    }

    #[test]
    fn codex_rollout_names() {
        assert_eq!(
            codex_thread_id(
                "rollout-2026-11-25T08-00-05-0199a213-81c0-7800-8aa1-bbab2a035a53.jsonl"
            )
            .as_deref(),
            Some("0199a213-81c0-7800-8aa1-bbab2a035a53")
        );
        assert_eq!(
            codex_thread_id("rollout-2026-11-25T08-00-05-0199a213-81c0-7800-8aa1-bbab2a035a53_0199a214-81c0-7800-8aa1-bbab2a035a53.jsonl").as_deref(),
            Some("0199a213-81c0-7800-8aa1-bbab2a035a53")
        );
        assert_eq!(
            codex_thread_id(
                "rollout-2026-11-25T08-00-05-0199a213-81c0-7800-8aa1-bbab2a035a53.jsonl.zst"
            ),
            None
        );
        assert_eq!(codex_thread_id("history.jsonl"), None);
    }
}
