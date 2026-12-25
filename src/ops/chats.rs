//! Claude's chats in a space (its transcripts and its windows), and what of a space its makers' apps reach.

use super::*;

/// One Claude conversation of a space, from its transcript on the hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chat {
    pub id: String,
    /// Claude Code's name for it.
    pub title: String,
    /// Unix seconds of the last write.
    pub modified: u64,
    pub kb: u64,
    /// The one conversation a single-mode or local-only space resumes.
    pub main: bool,
    /// Running in a window of its own (started from the hub in a Remote
    /// Control space).
    #[serde(default)]
    pub window: bool,
    /// Running anywhere: also a chat from the Claude app (see
    /// `chat_running`).
    #[serde(default)]
    pub running: bool,
    /// Claude Code asks something in its window and waits for the answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
    /// Which of the space's Claudes it is with ("claude", "claude.work").
    #[serde(default)]
    pub agent: String,
}

/// Transcripts: ~/.claude/projects/<dir>/<uuid>.jsonl, real files and
/// directories only (the space user owns these; root never follows a link
/// it may have planted), and the space's own: if ~/.claude were a link to
/// another space's, that space's chats are not this one's.
pub(crate) fn chat_files(key: &str) -> Vec<(String, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let Ok(uid) = space_uid(key) else {
        return Vec::new();
    };
    let projects = paths::space_home(key).join(".claude/projects");
    let Ok(dirs) = std::fs::read_dir(projects) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for d in dirs.flatten() {
        if !d.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(d.path()) else {
            continue;
        };
        for f in files.flatten() {
            let p = f.path();
            if !f.file_type().is_ok_and(|t| t.is_file())
                || !f.metadata().is_ok_and(|m| m.uid() == uid)
                || !p.extension().is_some_and(|e| e == "jsonl")
            {
                continue;
            }
            if let Some(id) = p
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| uuid::Uuid::parse_str(s).is_ok())
            {
                out.push((id.to_string(), p));
            }
        }
    }
    out
}

/// A chat's name, as Claude Code shows it: the name you gave it, else the
/// title Claude made up, else its first message.
pub fn chat_title(transcript: &str) -> Option<String> {
    let mut custom: Option<String> = None;
    let mut ai: Option<String> = None;
    let mut summary: Option<String> = None;
    let mut first: Option<String> = None;
    for line in transcript.lines() {
        let interesting = line.contains("\"custom-title\"")
            || line.contains("\"ai-title\"")
            || line.contains("\"summary\"")
            || (first.is_none() && line.contains("\"user\""));
        if !interesting {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let text = |k: &str| {
            v[k].as_str()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        match v["type"].as_str() {
            // The last one wins; an empty one clears the name.
            Some("custom-title") => custom = text("customTitle"),
            Some("ai-title") => ai = text("aiTitle"),
            Some("summary") => summary = text("summary"),
            Some("user") if first.is_none() && v["isMeta"].as_bool() != Some(true) => {
                first = user_text(&v["message"]["content"]);
            }
            _ => {}
        }
    }
    let t = custom.or(ai).or(summary).or(first)?;
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(if t.chars().count() > 80 {
        let mut s: String = t.chars().take(79).collect();
        s.push('…');
        s
    } else {
        t
    })
}

/// A transcript's text; of a big one only the start (its first message)
/// and the end (its latest name), which is where titles are.
pub(super) fn head_and_tail(path: &Path, len: u64, uid: u32) -> String {
    use std::io::{Read, Seek, SeekFrom};
    const PART: u64 = 1 << 20;
    // The space's own file (listed as one, but it may have been swapped
    // since), read no further than its listed length allows.
    let Ok(mut f) = sys::open_own(path, uid) else {
        return String::new();
    };
    let mut buf = Vec::new();
    if len <= 4 * PART {
        let _ = (&mut f).take(4 * PART).read_to_end(&mut buf);
    } else {
        let _ = (&mut f).take(PART).read_to_end(&mut buf);
        buf.push(b'\n');
        if f.seek(SeekFrom::Start(len - PART)).is_ok() {
            let _ = f.take(PART).read_to_end(&mut buf);
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

pub(super) fn user_text(c: &serde_json::Value) -> Option<String> {
    let t = match c {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(a) => a
            .iter()
            .find(|x| x["type"] == "text")
            .and_then(|x| x["text"].as_str())?
            .to_string(),
        _ => return None,
    };
    let t = t.trim();
    // Commands and other tool-made messages start with a tag.
    (!t.is_empty() && !t.starts_with('<')).then(|| t.to_string())
}

pub(crate) fn space_uid(key: &str) -> Result<u32> {
    Ok(sys::lookup_user(&paths::unix_user(key))
        .context("the space user is missing")?
        .uid)
}

/// A space's Claude, for what only Claude has (its chats here).
pub(crate) fn claude_of<'a>(name: &str, s: &'a Space) -> Result<&'a Run> {
    match s.run(CLAUDE) {
        Some(r) => Ok(r),
        None => bail!(
            "space {name} runs {}, not Claude",
            if s.agents.is_empty() {
                "no agent".to_string()
            } else {
                s.agents_text()
            }
        ),
    }
}

/// The one of a space's Claudes meant: the one named, else its first.
pub(crate) fn claude_named<'a>(name: &str, s: &'a Space, agent: Option<&str>) -> Result<&'a Run> {
    match agent.filter(|a| !a.is_empty()) {
        Some(a) => match s.run(a).filter(|r| r.kind() == CLAUDE) {
            Some(r) => Ok(r),
            None => bail!(
                "space {name} has no Claude named {a} (its agents: {})",
                s.agents_text()
            ),
        },
        None => claude_of(name, s),
    }
}

/// The one of a space's Claudes a chat is with: the one whose transcript
/// or window it is. A space with one Claude: that one, whatever the id.
pub(crate) fn claude_with<'a>(name: &str, s: &'a Space, id: &str) -> Result<&'a Run> {
    let first = claude_of(name, s)?;
    if s.of_kind(CLAUDE).count() < 2 {
        return Ok(first);
    }
    let whole = id.trim().to_ascii_lowercase();
    let has = |r: &Run| {
        find_chat(&r.key, id).is_ok()
            || (uuid::Uuid::parse_str(&whole).is_ok()
                && (main_conversation(s, r) == Some(whole.as_str())
                    || chat_windows(&r.key)
                        .iter()
                        .any(|w| whole.starts_with(w.as_str()))))
    };
    Ok(s.of_kind(CLAUDE).find(|r| has(r)).unwrap_or(first))
}

pub(crate) fn main_conversation<'a>(s: &'a Space, r: &'a Run) -> Option<&'a str> {
    (r.kind() == CLAUDE && (s.mode == Mode::Single || !s.remote_control))
        .then_some(s.conversation_of(r))
}

/// The chats of a space's Claudes, the latest first.
pub fn chat_list(name: &str) -> Result<Vec<Chat>> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?;
    claude_of(name, s)?;
    let mut chats = Vec::new();
    for r in s.of_kind(CLAUDE) {
        chats.extend(chats_of(s, r)?);
    }
    chats.sort_by_key(|c| std::cmp::Reverse(c.modified));
    chats.truncate(200);
    Ok(chats)
}

pub(super) fn chats_of(s: &Space, r: &Run) -> Result<Vec<Chat>> {
    let main = main_conversation(s, r);
    let uid = space_uid(&r.key)?;
    let windows = chat_windows(&r.key);
    let active = sys::unit_state(&paths::space_unit(&r.key)) == "active";
    let live = if active {
        live_chats(&r.key)
    } else {
        Some(Vec::new())
    };
    let mut chats: Vec<Chat> = chat_files(&r.key)
        .into_iter()
        .filter_map(|(id, p)| {
            let meta = std::fs::symlink_metadata(&p).ok()?;
            let modified = meta
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_secs();
            let text = head_and_tail(&p, meta.len(), uid);
            let main = main == Some(id.as_str());
            let own = windows.iter().find(|w| id.starts_with(w.as_str()));
            let window = own.is_some();
            let waiting = own.is_some_and(|w| crate::chat::window_asks(r, w));
            let running = active
                && (main
                    || window
                    || match &live {
                        Some(ids) => ids.contains(&id),
                        None => recently_used(&p),
                    });
            Some(Chat {
                title: chat_title(&text)
                    .map(|t| shown_title(&id, t))
                    .unwrap_or_else(|| "(no messages yet)".into()),
                main,
                window,
                running,
                waiting,
                id,
                modified,
                kb: meta.len().div_ceil(1024),
                agent: r.agent.clone(),
            })
        })
        .collect();
    chats.sort_by_key(|c| std::cmp::Reverse(c.modified));
    chats.truncate(200);
    Ok(chats)
}

/// A chat by its id, or a unique start of it (at least 4 characters).
pub(crate) fn find_chat(key: &str, id: &str) -> Result<(String, PathBuf)> {
    let id = id.trim().to_ascii_lowercase();
    if id.len() < 4 {
        bail!("give at least the first 4 characters of the chat id");
    }
    let mut found: Vec<(String, PathBuf)> = chat_files(key)
        .into_iter()
        .filter(|(i, _)| i.starts_with(&id))
        .collect();
    match found.len() {
        0 => bail!("no chat {id} in this space (thorn chat ls lists them)"),
        1 => Ok(found.remove(0)),
        _ => bail!("{id} matches several chats; give more of its id"),
    }
}

/// Whether a chat was written to in the last ten minutes.
pub(super) fn recently_used(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|e| e < Duration::from_secs(600))
}

/// The chats Claude Code is running in a space, from the list it keeps of
/// its live processes (~/.claude/sessions/<pid>.json). None: no such list
/// (an older Claude Code).
pub(super) fn live_chats(key: &str) -> Option<Vec<String>> {
    use std::io::Read;
    let uid = space_uid(key).ok()?;
    let dir = paths::space_home(key).join(".claude").join("sessions");
    let entries = std::fs::read_dir(dir).ok()?;
    let mut ids = Vec::new();
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_suffix(".json"))
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        if pid <= 1 || !Path::new(&format!("/proc/{pid}")).exists() {
            continue;
        }
        // The space writes these: a link to /dev/zero or a FIFO must not
        // make root read forever.
        let mut text = String::new();
        let read = sys::open_own(&e.path(), uid)
            .and_then(|f| Ok(f.take(64 * 1024).read_to_string(&mut text)?));
        if let Some(id) = read.ok().and_then(|_| session_of(&text)) {
            ids.push(id);
        }
    }
    Some(ids)
}

/// The chat a live-process file names.
pub(super) fn session_of(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    v["sessionId"].as_str().map(String::from)
}

/// Whether a chat is running now: the one a one-chat space runs, one in a
/// window of its own, or one Claude Code lists as live (a chat from the
/// Claude app). Without that list, one written to in the last ten minutes
/// counts as running.
pub(crate) fn chat_running(s: &Space, r: &Run, id: &str, path: &Path) -> bool {
    let active = sys::unit_state(&paths::space_unit(&r.key)) == "active";
    if !active {
        return false;
    }
    if main_conversation(s, r) == Some(id)
        || chat_windows(&r.key)
            .iter()
            .any(|w| id.starts_with(w.as_str()))
    {
        return true;
    }
    match live_chats(&r.key) {
        Some(ids) => ids.iter().any(|i| i == id),
        None => recently_used(path),
    }
}

pub(super) fn check_chat_name(title: &str) -> Result<&str> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 100 || title.chars().any(char::is_control) {
        bail!("a chat name is 1 to 100 characters on one line");
    }
    Ok(title)
}

/// The name Claude Code is given for a new chat the hub starts: its id's
/// start, so it can be told apart in the Claude app, and the name.
pub(super) fn claude_name(id: &str, title: &str) -> String {
    format!("{} {title}", &id[..8])
}

/// A chat's name as the hub shows it: without the id's start that
/// `claude_name` put before it for the Claude app (the hub shows the id
/// apart), so Claude and Codex chats read alike.
pub fn shown_title(id: &str, title: String) -> String {
    match id.get(..8).and_then(|p| title.strip_prefix(p)) {
        Some(rest) if rest.starts_with(' ') && !rest.trim().is_empty() => rest.trim().to_string(),
        _ => title,
    }
}

/// Deletes a chat's transcript (and its subagent files) from the hub.
pub fn chat_rm(name: &str, id: &str) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?;
    let r = claude_with(name, s, id)?;
    let (id, path) = find_chat(&r.key, id)?;
    if main_conversation(s, r) == Some(id.as_str()) {
        bail!(
            "space {name} runs this chat; start a new chat or continue another one (the space \
             switches to it), then delete this one"
        );
    }
    let meta = std::fs::symlink_metadata(&path)?;
    if !meta.is_file() || meta.uid() != space_uid(&r.key)? {
        bail!("{} is not the space's own transcript", path.display());
    }
    // One the hub started in a window of its own is stopped first.
    close_window(&r.key, &id)?;
    if chat_running(s, r, &id, &path) {
        bail!("this chat is running in the Claude app; end it there (or stop the space) first");
    }
    std::fs::remove_file(&path)?;
    let extra = path.with_extension("");
    if std::fs::symlink_metadata(&extra).is_ok_and(|m| m.is_dir()) {
        std::fs::remove_dir_all(&extra)?;
    }
    Ok(id)
}

/// What `chat_open` did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatOpened {
    pub id: String,
    /// The space was running and was restarted into the chat.
    pub restarted: bool,
    /// It runs in a window of its own (a Remote Control space).
    #[serde(default)]
    pub window: bool,
}

/// Stops a chat the hub started in a window of its own (a Remote Control
/// space). It drops out of the Claude app; Continue starts it again.
pub fn chat_stop(name: &str, id: &str) -> Result<String> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?;
    let r = claude_with(name, s, id)?;
    let (id, _) = find_chat(&r.key, id)?;
    if main_conversation(s, r) == Some(id.as_str()) {
        bail!("space {name} runs this chat: stop the space instead");
    }
    if !close_window(&r.key, &id)? {
        bail!(
            "this chat was not started from the hub, so it is not stopped here: end it in the Claude app"
        );
    }
    Ok(id)
}

/// Closes the window a chat runs in, if it has one, and waits (up to ten
/// seconds) for Claude Code to finish writing. Whether there was one.
pub(crate) fn close_window(key: &str, id: &str) -> Result<bool> {
    let Some(w) = chat_windows(key)
        .into_iter()
        .find(|w| id.starts_with(w.as_str()))
    else {
        return Ok(false);
    };
    let sock = paths::tmux_socket(key);
    let sock = sock.to_str().context("socket path")?;
    let target = format!("chat-{w}");
    // Ctrl-C twice is how Claude Code is quit by hand; it then saves the
    // chat. The window goes when it exits.
    for _ in 0..2 {
        let _ = sys::run_as(
            &paths::unix_user(key),
            "tmux",
            &["-S", sock, "send-keys", "-t", &target, "C-c"],
        );
        std::thread::sleep(Duration::from_millis(300));
    }
    for _ in 0..40 {
        if !chat_windows(key).contains(&w) {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    sys::run_as(
        &paths::unix_user(key),
        "tmux",
        &["-S", sock, "kill-window", "-t", &target],
    )?;
    Ok(true)
}

/// The first 8 characters of the chats running in windows of their own.
pub(crate) fn chat_windows(key: &str) -> Vec<String> {
    let sock = paths::tmux_socket(key);
    let Some(sock) = sock.to_str().filter(|_| sock.exists()) else {
        return Vec::new();
    };
    sys::output_as(
        &paths::unix_user(key),
        "tmux",
        &["-S", sock, "list-windows", "-F", "#{window_name}"],
    )
    .unwrap_or_default()
    .lines()
    .filter_map(|l| l.strip_prefix("chat-"))
    .map(String::from)
    .collect()
}

/// A Remote Control space: a new chat (or an earlier one) in a window of
/// its own next to the Remote Control server, itself on Remote Control,
/// so it shows in the Claude app. It runs until it is closed or the space
/// stops.
pub(super) fn open_window(
    name: &str,
    s: &Space,
    r: &Run,
    cfg: &Config,
    id: Option<&str>,
    title: Option<&str>,
) -> Result<ChatOpened> {
    let sock = paths::tmux_socket(&r.key);
    if !sock.exists() || sys::unit_state(&paths::space_unit(&r.key)) != "active" {
        bail!(
            "{} in space {name} is not running; start it first",
            crate::config::agent_title(&r.agent)
        );
    }
    let (id, resume) = match id {
        None => (uuid::Uuid::new_v4().to_string(), false),
        Some(i) => {
            let (id, path) = find_chat(&r.key, i)?;
            if chat_running(s, r, &id, &path) {
                bail!("this chat is running already; continue it in the Claude app");
            }
            (id, true)
        }
    };
    if chat_windows(&r.key)
        .iter()
        .any(|w| id.starts_with(w.as_str()))
    {
        bail!("this chat is already running");
    }
    let l = render::launch(name, s, r, cfg);
    let window = format!("chat-{}", &id[..8]);
    let home = r.home();
    let workdir = r.workdir();
    let env_home = format!("HOME={}", home.display());
    let env_agent = format!("SSH_AUTH_SOCK={}", paths::agent_socket(&r.key).display());
    let prefix = crate::runner::remote_control_prefix(&l);
    let mut args: Vec<&str> = vec![
        "-S",
        sock.to_str().context("socket path")?,
        "new-window",
        "-d",
        "-n",
        &window,
        "-c",
        workdir.to_str().context("work path")?,
        "-e",
        &env_home,
        "-e",
        &env_agent,
        "-e",
        "DISABLE_AUTOUPDATER=1",
        "--",
        &l.bin,
        if resume { "--resume" } else { "--session-id" },
        &id,
    ];
    let named = title.filter(|_| !resume).map(|t| claude_name(&id, t));
    if let Some(t) = &named {
        args.extend(["--name", t]);
    }
    // Without a name after it, so the Claude app shows the chat's own name
    // (see runner::remote_control_prefix).
    args.push("--remote-control");
    args.extend(prefix.iter().map(String::as_str));
    args.extend(l.args.iter().map(String::as_str));
    sys::run_as(&r.user(), "tmux", &args)?;
    Ok(ChatOpened {
        id,
        restarted: false,
        window: true,
    })
}

/// Makes a one-conversation space (single mode, or without Remote Control)
/// run a new conversation (`id` None) or an earlier one. The chat it ran
/// before stays in the list. With Remote Control in server mode there is
/// nothing to switch: new chats are started from the Claude app.
/// `agent`: which of the space's Claudes a new one is with (None: its
/// first); an earlier one stays with the Claude it is with.
pub fn chat_open(
    name: &str,
    id: Option<&str>,
    title: Option<&str>,
    agent: Option<&str>,
) -> Result<ChatOpened> {
    let title = title.map(str::trim).filter(|t| !t.is_empty());
    if let Some(t) = title {
        check_chat_name(t)?;
    }
    let title = title.filter(|_| id.is_none());
    let mut ctx = Ctx::open()?;
    let s = ctx.state.space(name)?.clone();
    let r = match id {
        Some(i) => claude_with(name, &s, i)?,
        None => claude_named(name, &s, agent)?,
    }
    .clone();
    if main_conversation(&s, &r).is_none() {
        let cfg = ctx.cfg.clone();
        drop(ctx);
        return open_window(name, &s, &r, &cfg, id, title);
    }
    let id = match id {
        None => uuid::Uuid::new_v4().to_string(),
        Some(i) => find_chat(&r.key, i)?.0,
    };
    if id == s.conversation_of(&r) {
        return Ok(ChatOpened {
            id,
            restarted: false,
            window: false,
        });
    }
    let sp = ctx.state.spaces.get_mut(name).expect("checked");
    let named = title.map(|t| claude_name(&id, t));
    match sp.agents.iter_mut().find(|x| x.key == r.key) {
        // One of several, with a conversation of its own.
        Some(x) if x.conversation.is_some() => {
            x.conversation = Some(id.clone());
            x.title = named;
        }
        _ => {
            sp.conversation = id.clone();
            sp.title = named;
        }
    }
    ctx.commit()?;
    drop(ctx);
    let unit = paths::space_unit(&r.key);
    let restarted = sys::unit_state(&unit) == "active";
    if restarted {
        sys::systemctl(&["restart", &unit])?;
    }
    Ok(ChatOpened {
        id,
        restarted,
        window: false,
    })
}

/// Turns Remote Control on or off for a Claude space. Returns whether the
/// space was restarted for it.
pub fn space_set_remote(name: &str, on: bool) -> Result<bool> {
    let mut ctx = Ctx::open()?;
    let s = ctx
        .state
        .spaces
        .get_mut(name)
        .with_context(|| format!("no space named {name:?} (thorn ls lists them)"))?;
    let Some(r) = s.run(CLAUDE) else {
        bail!(
            "space {name} runs no Claude, and this is Claude's Remote Control (for Codex: thorn codex remote {name})"
        );
    };
    let unit = paths::space_unit(&r.key);
    if s.remote_control == on {
        return Ok(false);
    }
    s.remote_control = on;
    ctx.commit()?;
    drop(ctx);
    if sys::unit_state(&unit) == "active" {
        sys::systemctl(&["restart", &unit])?;
        return Ok(true);
    }
    Ok(false)
}

/// Which permission requests of a space's ACP agent (Antigravity) its
/// bridge allows by itself. Takes effect at its next request, without a
/// restart. Returns the agent's name.
pub fn space_set_auto_allow(
    name: &str,
    agent: Option<&str>,
    allow: crate::state::AutoAllow,
    by: &str,
) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let at = {
        let s = ctx.state.space(name)?;
        s.agents
            .iter()
            .position(|r| ctx.cfg.acp(&r.agent) && agent.map_or(true, |a| a == r.agent))
    };
    let s = ctx
        .state
        .spaces
        .get_mut(name)
        .with_context(|| format!("no space named {name:?} (thorn ls lists them)"))?;
    let key = s.key.clone();
    let Some(r) = at.and_then(|i| s.agents.get_mut(i)) else {
        bail!("space {name} has no agent behind the hub's ACP bridge (Antigravity)");
    };
    let agent = r.agent.clone();
    if r.auto_allow == allow {
        return Ok(agent);
    }
    r.auto_allow = allow;
    ctx.commit()?;
    drop(ctx);
    crate::activity::record(
        &key,
        "",
        by,
        "",
        &format!(
            "{} permission requests: {}",
            crate::config::agent_title(&agent),
            match allow {
                crate::state::AutoAllow::Ask => "each asks",
                crate::state::AutoAllow::Ssh => "ssh and scp to its machines allowed by themselves",
                crate::state::AutoAllow::All => "all allowed by themselves",
            }
        ),
    )?;
    Ok(agent)
}

/// Turns Remote Control on or off for an Antigravity space: the
/// Antigravity app (antigravity.google.com) reaches it through Google. Its
/// bridge follows within seconds, without a restart.
pub fn space_set_antigravity_remote(name: &str, on: bool, by: &str) -> Result<()> {
    let mut ctx = Ctx::open()?;
    let s = ctx
        .state
        .spaces
        .get_mut(name)
        .with_context(|| format!("no space named {name:?} (thorn ls lists them)"))?;
    let key = s.key.clone();
    let Some(r) = s.run_mut(crate::config::ANTIGRAVITY) else {
        bail!("space {name} runs no Antigravity");
    };
    if r.remote.on == on {
        return Ok(());
    }
    r.remote.on = on;
    ctx.commit()?;
    drop(ctx);
    crate::activity::record(
        &key,
        "",
        by,
        "",
        if on {
            "turned on Remote Control for the Antigravity app"
        } else {
            "turned off Remote Control for the Antigravity app"
        },
    )
}

/// The name the Antigravity app lists an Antigravity space under ("":
/// its Remote Control name again). Returns the name it now has there.
pub fn space_set_antigravity_name(name: &str, app_name: &str, by: &str) -> Result<String> {
    let app_name = app_name.trim();
    if app_name.chars().count() > 64 || app_name.chars().any(char::is_control) {
        bail!("a name of at most 64 characters, on one line");
    }
    let mut ctx = Ctx::open()?;
    let s = ctx
        .state
        .spaces
        .get_mut(name)
        .with_context(|| format!("no space named {name:?} (thorn ls lists them)"))?;
    let key = s.key.clone();
    let new = (!app_name.is_empty() && app_name != s.rc_name).then(|| app_name.to_string());
    let shown = new.clone().unwrap_or_else(|| s.rc_name.clone());
    let Some(r) = s.run_mut(crate::config::ANTIGRAVITY) else {
        bail!("space {name} runs no Antigravity");
    };
    if r.remote.name == new {
        return Ok(shown);
    }
    r.remote.name = new;
    ctx.commit()?;
    drop(ctx);
    crate::activity::record(
        &key,
        "",
        by,
        "",
        &format!("named it {shown} in the Antigravity app"),
    )?;
    Ok(shown)
}

/// Turns Remote Control on or off for a Codex space: the Codex app on
/// paired devices reaches it through OpenAI's relay. Returns whether the
/// space was restarted for it.
pub fn space_set_codex_remote(name: &str, on: bool, by: &str) -> Result<bool> {
    let mut ctx = Ctx::open()?;
    let s = ctx
        .state
        .spaces
        .get_mut(name)
        .with_context(|| format!("no space named {name:?} (thorn ls lists them)"))?;
    let key = s.key.clone();
    let Some(r) = s.run_mut(crate::config::CODEX) else {
        bail!("space {name} runs no Codex");
    };
    let unit = paths::space_unit(&r.key);
    if r.remote.on == on {
        return Ok(false);
    }
    r.remote.on = on;
    ctx.commit()?;
    drop(ctx);
    crate::activity::record(
        &key,
        "",
        by,
        "",
        if on {
            "turned on Remote Control for the Codex app"
        } else {
            "turned off Remote Control for the Codex app"
        },
    )?;
    if sys::unit_state(&unit) == "active" {
        sys::systemctl(&["restart", &unit])?;
        return Ok(true);
    }
    Ok(false)
}
