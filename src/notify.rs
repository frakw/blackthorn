//! Notifications: a few things only the hub knows, pushed to an ntfy topic
//! (ntfy.sh or your own ntfy server).
//!
//! The topic URL and token live in a root-only file: on ntfy.sh the topic
//! name is all it takes to read or send, so spaces must not see it. Messages
//! carry names and states only, never secrets.

use crate::state::{now, State};
use crate::{ops, paths, sys};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::net::IpAddr;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Notify {
    /// The topic URL, e.g. https://ntfy.sh/blackthorn-k3x9... Empty: off.
    #[serde(default)]
    pub url: String,
    /// Access token for a protected topic (sent as a Bearer token).
    #[serde(default)]
    pub token: String,
}

impl Notify {
    pub fn load() -> Notify {
        std::fs::read_to_string(paths::NOTIFY_FILE)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn on(&self) -> bool {
        !self.url.is_empty()
    }
}

/// What the settings page shows: never the token, and only as much of the
/// topic as tells you which one it is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NotifyView {
    pub url: String,
    pub token: bool,
}

pub fn view() -> NotifyView {
    let n = Notify::load();
    NotifyView {
        url: n.url,
        token: !n.token.is_empty(),
    }
}

pub fn check_url(url: &str) -> Result<()> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .context("the topic URL starts with https:// (or http:// for your own server)")?;
    let (host, topic) = rest
        .split_once('/')
        .context("the URL needs a topic: https://ntfy.sh/<topic>")?;
    if host.is_empty() || topic.is_empty() || topic.contains('/') {
        bail!("the URL looks like https://<server>/<topic>");
    }
    let ok = |c: char| c.is_ascii_alphanumeric() || "-_.:[]".contains(c);
    if !host.chars().all(ok)
        || !topic
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
    {
        bail!("the server and topic may hold letters, digits, - and _ only");
    }
    if topic.len() < 12 && host == "ntfy.sh" {
        bail!("on ntfy.sh anyone who knows the topic can read it; use a long random one (Suggest picks one)");
    }
    Ok(())
}

/// A topic name nobody will guess.
pub fn random_topic() -> String {
    let b = crate::webauth::random_bytes::<12>();
    let s: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("blackthorn-{s}")
}

/// Saves the settings (empty url: off). `token: None` keeps the current one.
pub fn set(url: &str, token: Option<&str>) -> Result<()> {
    let url = url.trim();
    let mut n = Notify::load();
    if url.is_empty() {
        n = Notify::default();
    } else {
        check_url(url)?;
        if n.url != url {
            n.token.clear();
        }
        n.url = url.to_string();
    }
    if let Some(t) = token {
        let t = t.trim();
        if t.chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"')
        {
            bail!("that does not look like an access token");
        }
        n.token = t.to_string();
    }
    sys::write_file(
        Path::new(paths::NOTIFY_FILE),
        &toml::to_string(&n)?,
        0o600,
        None,
    )
}

/// Sends one message now.
pub fn send(n: &Notify, title: &str, body: &str, tags: &str) -> Result<()> {
    send_linked(n, title, body, tags, "")
}

/// Sends one message now; tapping it opens `click` (when not empty).
pub fn send_linked(n: &Notify, title: &str, body: &str, tags: &str, click: &str) -> Result<()> {
    if !n.on() {
        bail!("notifications are off");
    }
    let cfg = curl_config(n, title, body, tags, click);
    let mut child = Command::new("curl")
        .args([
            "-sS",
            "-f",
            "-m",
            "15",
            "--proto",
            "=https,http",
            "-o",
            "/dev/null",
            "-K",
            "-",
        ])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running curl")?;
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(cfg.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "could not send the notification: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// What curl is given on standard input (so the topic and token never show
/// in `ps`). The body goes as data-raw: as data-binary, a body starting
/// with @ (a command a space asks root for, say) names a file for curl,
/// root here, to read and send.
fn curl_config(n: &Notify, title: &str, body: &str, tags: &str, click: &str) -> String {
    let mut cfg = format!(
        "url = {}\nheader = {}\ndata-raw = {}\n",
        quote(&n.url),
        quote(&format!("Title: {}", one_line(title))),
        quote(body),
    );
    if !tags.is_empty() {
        cfg.push_str(&format!("header = {}\n", quote(&format!("Tags: {tags}"))));
    }
    if !click.is_empty() {
        cfg.push_str(&format!(
            "header = {}\n",
            quote(&format!("Click: {}", one_line(click)))
        ));
    }
    if !n.token.is_empty() {
        cfg.push_str(&format!(
            "header = {}\n",
            quote(&format!("Authorization: Bearer {}", n.token))
        ));
    }
    cfg
}

/// A string in curl's config syntax.
fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn test() -> Result<()> {
    send(
        &Notify::load(),
        &format!("blackthorn on {}", sys::hostname()),
        "Notifications work.",
        "white_check_mark",
    )
}

/// What was last reported, so each thing is said once.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Seen {
    /// Space name -> the bad state reported ("failed", "needs login").
    #[serde(default)]
    spaces: BTreeMap<String, String>,
    #[serde(default)]
    release: String,
    #[serde(default)]
    release_checked: u64,
    /// Machines whose clock was reported off.
    #[serde(default)]
    clocks: std::collections::BTreeSet<String>,
    /// How full the hub's disk was last said to be (see `disk_level`).
    #[serde(default)]
    disk: String,
    /// The hub's own clock was said to be out of sync.
    #[serde(default)]
    hub_clock: bool,
    /// Chats said to wait for an answer ("space/agent/id"): each is said
    /// once, and again when it asks anew after an answer.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    chats: std::collections::BTreeSet<String>,
    /// Notices that could not be sent: tried again each minute, for a day.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unsent: Vec<Unsent>,
}

/// A notice waiting to be sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Unsent {
    title: String,
    body: String,
    tags: String,
    /// Unix seconds of the first try.
    since: u64,
}

/// How long a notice that cannot be sent is kept, and how many of them.
const UNSENT_FOR: u64 = 24 * 3600;
const UNSENT_MOST: usize = 50;

/// Sends the notices still waiting, then the new ones; those that fail
/// wait for the next minute (a day at most). What still waits.
fn deliver(
    waiting: Vec<Unsent>,
    new: Vec<(String, String, &str)>,
    now: u64,
    mut send: impl FnMut(&str, &str, &str) -> Result<()>,
) -> Vec<Unsent> {
    let all = waiting
        .into_iter()
        .filter(|u| now.saturating_sub(u.since) < UNSENT_FOR)
        .chain(new.into_iter().map(|(title, body, tags)| Unsent {
            title,
            body,
            tags: tags.to_string(),
            since: now,
        }));
    let mut left = Vec::new();
    for u in all {
        if let Err(e) = send(&u.title, &u.body, &u.tags) {
            // Said once, not every minute of a day.
            if u.since == now {
                eprintln!("{e:#}; trying again each minute, for a day");
            }
            left.push(u);
        }
    }
    let over = left.len().saturating_sub(UNSENT_MOST);
    left.drain(..over);
    left
}

/// How full a disk is, from the share of it still free: "" (fine), "low"
/// (under 10%) or "full" (under 3%). Once low, it stays low until 15% is
/// free again, so a disk at the line is not reported again and again.
fn disk_level(free_pct: u64, was: &str) -> &'static str {
    if free_pct < 3 {
        "full"
    } else if free_pct < 10 || (free_pct < 15 && !was.is_empty()) {
        "low"
    } else {
        ""
    }
}

fn rank(level: &str) -> u8 {
    match level {
        "full" => 2,
        "low" => 1,
        _ => 0,
    }
}

/// Bytes, for people: "12.3 GB".
fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// The fullest of the disks the hub keeps its state and the spaces' files
/// on: (free bytes, total bytes, free percent).
fn hub_disk() -> Option<(u64, u64, u64)> {
    [paths::SPACES_DIR, paths::STATE_DIR]
        .iter()
        .filter_map(|p| sys::disk_space(Path::new(p)))
        .filter(|(_, total)| *total > 0)
        .map(|(free, total)| (free, total, free.saturating_mul(100) / total))
        .min_by_key(|d| d.2)
}

/// A message when the disk got fuller than last said (and None when it is
/// as before or better; `seen` follows it either way).
fn disk_message(seen: &mut String, free: u64, total: u64, pct: u64) -> Option<(String, String)> {
    let level = disk_level(pct, seen);
    let worse = rank(level) > rank(seen);
    *seen = level.to_string();
    if !worse {
        return None;
    }
    let title = if level == "full" {
        "the disk is almost full"
    } else {
        "the disk is getting full"
    };
    Some((
        title.to_string(),
        format!(
            "{} of {} free ({pct}%) where the hub keeps its state and the spaces' files. \
             When it runs out, the spaces' chats fail and the hub cannot save changes. \
             What takes the room: sudo du -sh {}/*",
            gb(free),
            gb(total),
            paths::SPACES_DIR
        ),
    ))
}

const RELEASE_EVERY: u64 = 6 * 3600;

/// Run every minute by `thorn _tick`: report what changed. `lifted`: the
/// blocks that tick just let go; `root_ended`: (space, machine) whose root
/// time ran out.
pub fn tick(
    cfg: &crate::config::Config,
    state: &State,
    lifted: &[String],
    root_ended: &[(String, String)],
) {
    let n = Notify::load();
    let attempts = take_connect_back_attempts();
    if !n.on() {
        return;
    }
    let host = sys::hostname();
    let mut seen: Seen = std::fs::read_to_string(paths::NOTIFY_SEEN_FILE)
        .ok()
        .and_then(|t| toml::from_str(&t).ok())
        .unwrap_or_default();
    let mut msgs: Vec<(String, String, &str)> = Vec::new();

    for ip in attempts {
        let who = state
            .hosts
            .iter()
            .find(|(_, h)| h.address == ip)
            .map(|(n, _)| format!("machine {n} ({ip})"))
            .unwrap_or_else(|| ip.to_string());
        msgs.push((
            format!("{who} tried to connect to the hub"),
            "The firewall dropped it. A managed machine should never connect back; \
             check what on it is doing so."
                .into(),
            "warning",
        ));
    }
    for (name, s) in &state.spaces {
        // Its first agent that needs you.
        let bad = s.agents.iter().find_map(|r| {
            let b = ops::agent_state(cfg, r);
            if !matches!(b.as_str(), "needs login" | "failed" | "waiting for you") {
                return None;
            }
            Some(if s.agents.len() > 1 {
                format!("{b} ({})", r.agent)
            } else {
                b.to_string()
            })
        });
        match bad.as_deref() {
            Some(b) if seen.spaces.get(name).map(String::as_str) != Some(b) => {
                seen.spaces.insert(name.clone(), b.into());
                let body = if b.starts_with("failed") {
                    "It stopped with an error, or keeps stopping; see its terminal on its page in the web UI, or `thorn screen`."
                } else if b.starts_with("waiting") {
                    "Its terminal asks something and waits for the answer; see its page in the web UI, or `thorn attach`."
                } else {
                    "Sign it in from its page in the web UI, or with `thorn login`."
                };
                msgs.push((format!("space {name} {b}"), body.into(), "rotating_light"));
            }
            Some(_) => {}
            None => {
                seen.spaces.remove(name);
            }
        }
    }
    seen.spaces.retain(|n, _| state.spaces.contains_key(n));
    // A chat whose agent asks something (may it run this, which of
    // these) and waits: the thing a phone in a pocket should hear of.
    let (waiting, unknown) = chats_waiting(cfg, state);
    let new: Vec<&Waiting> = waiting
        .iter()
        .filter(|w| seen.chats.insert(w.key()))
        .collect();
    let body = "Its agent asks something and goes on once you answer: open the chat in the web UI.";
    if new.len() > MANY_CHATS {
        // Not one notice each (after a night, or the first time).
        msgs.push((
            format!("{} chats wait for your answer", new.len()),
            "Their agents ask something and go on once you answer: see Chats in the web UI.".into(),
            "raised_hand",
        ));
    } else {
        for w in new {
            let title = format!(
                "{}: a chat of {} waits for your answer",
                w.space,
                crate::agents::title(&w.agent)
            );
            // With its link at once; if that fails, without it, in line
            // with the rest (which is tried again for a day).
            let click = chat_link(&cfg.web, w);
            if send_linked(&n, &format!("{host}: {title}"), body, "raised_hand", &click).is_err() {
                msgs.push((title, body.into(), "raised_hand"));
            }
        }
    }
    seen.chats.retain(|k| {
        waiting.iter().any(|w| &w.key() == k) || unknown.iter().any(|u| k.starts_with(u.as_str()))
    });
    let clocks = crate::clock::load();
    for name in state.hosts.keys() {
        let off = crate::clock::offset_in(&clocks, name, crate::state::now());
        match crate::clock::problem(off) {
            Some(p) if seen.clocks.insert(name.clone()) => {
                msgs.push((format!("the clock of {name} is off"), p, "alarm_clock"));
            }
            Some(_) => {}
            None => {
                seen.clocks.remove(name);
            }
        }
    }
    seen.clocks.retain(|n| state.hosts.contains_key(n));
    match ops::clock_synced() {
        Some(false) if !seen.hub_clock => {
            seen.hub_clock = true;
            msgs.push((
                "the hub's clock is not kept in time".into(),
                "NTP is not synchronising it, so authenticator codes may be refused as it drifts. \
                 On the hub: timedatectl; turn it on with timedatectl set-ntp true."
                    .into(),
                "alarm_clock",
            ));
        }
        Some(false) => {}
        _ => seen.hub_clock = false,
    }
    if let Some((free, total, pct)) = hub_disk() {
        if let Some((title, body)) = disk_message(&mut seen.disk, free, total, pct) {
            msgs.push((title, body, "floppy_disk"));
        }
    }
    for h in lifted {
        msgs.push((
            format!("block on {h} lifted"),
            "Spaces can reach it again.".into(),
            "unlock",
        ));
    }
    for (s, h) in root_ended {
        let back = state
            .spaces
            .get(s)
            .and_then(|x| x.machine(h))
            .map(|m| m.access.to_string())
            .unwrap_or_else(|| "its usual login".into());
        msgs.push((
            format!("root of space {s} on {h} ended"),
            format!("Its time ran out. It goes on as {back}; its chats are still running."),
            "lock",
        ));
    }
    let t = now();
    if t.saturating_sub(seen.release_checked) >= RELEASE_EVERY {
        seen.release_checked = t;
        let u = ops::update_check();
        let latest = u.latest.clone().unwrap_or_default();
        if u.newer && latest != seen.release {
            seen.release = latest.clone();
            msgs.push((
                format!("blackthorn {latest} is out"),
                format!(
                    "This hub runs {}. Update from Settings in the web UI, or: sudo thorn update",
                    u.current
                ),
                "package",
            ));
        }
    }
    let msgs = msgs
        .into_iter()
        .map(|(title, body, tags)| (format!("{host}: {title}"), body, tags))
        .collect();
    seen.unsent = deliver(
        std::mem::take(&mut seen.unsent),
        msgs,
        t,
        |title, body, tags| send(&n, title, body, tags),
    );
    if let Ok(text) = toml::to_string(&seen) {
        let _ = sys::write_file(Path::new(paths::NOTIFY_SEEN_FILE), &text, 0o600, None);
    }
}

/// More chats than this starting to wait in one minute are said in one
/// notice.
const MANY_CHATS: usize = 3;

/// A chat whose agent waits for an answer.
#[derive(Debug, Clone, PartialEq)]
struct Waiting {
    space: String,
    agent: String,
    id: String,
}

impl Waiting {
    fn key(&self) -> String {
        format!("{}/{}/{}", self.space, self.agent, self.id)
    }
}

/// The chats that wait for an answer now, and the agents whose chats
/// could not be asked for (as "space/agent/": what was said of theirs
/// stays said).
fn chats_waiting(cfg: &crate::config::Config, state: &State) -> (Vec<Waiting>, Vec<String>) {
    let (mut waiting, mut unknown) = (Vec::new(), Vec::new());
    for (name, _, r) in state.runs() {
        if sys::unit_state(&paths::space_unit(&r.key)) != "active" {
            continue;
        }
        let mut found = |id: String| {
            waiting.push(Waiting {
                space: name.to_string(),
                agent: r.agent.clone(),
                id,
            })
        };
        if cfg.bridged(&r.agent) {
            let list = crate::bridge::call(
                &r.key,
                serde_json::json!({"op": "list"}),
                std::time::Duration::from_secs(5),
            )
            .ok()
            .and_then(|v| serde_json::from_value::<Vec<crate::bridge::Chat>>(v).ok());
            match list {
                Some(chats) => chats
                    .into_iter()
                    .filter(|c| c.state == "waiting")
                    .for_each(|c| found(c.id)),
                None => unknown.push(format!("{name}/{}/", r.agent)),
            }
        } else if r.kind() == crate::config::CLAUDE {
            // Claude's chats started from the hub each have a window,
            // named after the start of the chat's id.
            let windows = ops::chat_windows(&r.key);
            if windows.is_empty() {
                continue;
            }
            let files = ops::chat_files(&r.key);
            for w in windows {
                if crate::chat::window_asks(r, &w) {
                    let id = files
                        .iter()
                        .map(|(id, _)| id)
                        .find(|id| id.starts_with(w.as_str()))
                        .cloned()
                        .unwrap_or(w);
                    found(id);
                }
            }
        }
    }
    (waiting, unknown)
}

/// Where the chat is in the web UI, for a notice to open: known when the
/// web UI has a name (HTTPS); its bare addresses may be ones a phone
/// cannot reach.
fn chat_link(web: &crate::config::Web, w: &Waiting) -> String {
    if !web.https() {
        return String::new();
    }
    let enc = crate::webauth::url_encode;
    crate::tls::origins(web)
        .first()
        .map(|o| {
            format!(
                "{o}/space/{}/{}/chat/{}",
                enc(&w.space),
                enc(&w.agent),
                enc(&w.id)
            )
        })
        .unwrap_or_default()
}

/// Addresses the firewall saw trying to open connections to the hub since
/// the last call (the firewall's `tried` sets, emptied here).
fn take_connect_back_attempts() -> Vec<IpAddr> {
    let mut out = Vec::new();
    for set in [crate::firewall::TRIED4, crate::firewall::TRIED6] {
        let Ok(o) = Command::new("nft")
            .args(["-j", "list", "set", "inet", crate::firewall::TABLE, set])
            .output()
        else {
            continue;
        };
        if !o.status.success() {
            continue;
        }
        out.extend(parse_set_elements(&String::from_utf8_lossy(&o.stdout)));
        let _ = Command::new("nft")
            .args(["flush", "set", "inet", crate::firewall::TABLE, set])
            .status();
    }
    out.sort();
    out.dedup();
    out
}

/// The addresses in `nft -j list set` output.
fn parse_set_elements(json: &str) -> Vec<IpAddr> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in v["nftables"].as_array().into_iter().flatten() {
        for e in item["set"]["elem"].as_array().into_iter().flatten() {
            // A plain address, or {"elem": {"val": address, ...}}.
            let a = e.as_str().or_else(|| e["elem"]["val"].as_str());
            if let Some(ip) = a.and_then(|s| s.parse().ok()) {
                out.push(ip);
            }
        }
    }
    out
}

// ------------------------------------------------------------ commands

pub fn cmd_show() -> Result<()> {
    sys::require_root()?;
    let v = view();
    if v.url.is_empty() {
        println!("notifications are off; turn them on with: sudo thorn notify set [URL]");
    } else {
        println!(
            "notifications go to {}{}",
            v.url,
            if v.token {
                " (with an access token)"
            } else {
                ""
            }
        );
        println!("subscribe to that topic in the ntfy app; try it with: sudo thorn notify test");
    }
    Ok(())
}

/// `url` None: a new random topic on ntfy.sh. `ask_token`: read an access
/// token from the terminal (or standard input).
pub fn cmd_set(url: Option<String>, ask_token: bool) -> Result<()> {
    sys::require_root()?;
    let url = url.unwrap_or_else(|| format!("https://ntfy.sh/{}", random_topic()));
    let token = if ask_token {
        use std::io::{BufRead, IsTerminal};
        if std::io::stdin().is_terminal() {
            print!("access token: ");
            std::io::stdout().flush()?;
        }
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Some(line.trim().to_string())
    } else {
        None
    };
    set(&url, token.as_deref())?;
    println!("notifications go to {url}");
    println!(
        "subscribe to it in the ntfy app (or open it in a browser), then: sudo thorn notify test"
    );
    Ok(())
}

pub fn cmd_off() -> Result<()> {
    sys::require_root()?;
    set("", None)?;
    println!("notifications are off");
    Ok(())
}

pub fn cmd_test() -> Result<()> {
    sys::require_root()?;
    test()?;
    println!("sent");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_that_failed_is_sent_later_once() {
        let mut sent: Vec<String> = Vec::new();
        let new = vec![(
            "a: space x failed".to_string(),
            "body".to_string(),
            "rotating_light",
        )];
        // The service is down.
        let left = deliver(Vec::new(), new, 1000, |_, _, _| bail!("down"));
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].since, 1000);
        // Still down a minute on; then up.
        let left = deliver(left, Vec::new(), 1060, |_, _, _| bail!("down"));
        assert_eq!(left.len(), 1);
        let left = deliver(left, Vec::new(), 1120, |t, _, tags| {
            sent.push(format!("{t} [{tags}]"));
            Ok(())
        });
        assert!(left.is_empty());
        let left = deliver(left, Vec::new(), 1180, |t, _, _| {
            sent.push(t.to_string());
            Ok(())
        });
        assert!(left.is_empty());
        assert_eq!(sent, ["a: space x failed [rotating_light]"]);
        // After a day it is given up, and the oldest go first when many wait.
        let old = vec![Unsent {
            title: "t".into(),
            body: "b".into(),
            tags: "x".into(),
            since: 0,
        }];
        assert!(deliver(old, Vec::new(), UNSENT_FOR, |_, _, _| bail!("down")).is_empty());
        let many: Vec<_> = (0..60)
            .map(|i| (format!("n{i}"), String::new(), "x"))
            .collect();
        let left = deliver(Vec::new(), many, 5, |_, _, _| bail!("down"));
        assert_eq!(left.len(), UNSENT_MOST);
        assert_eq!(left[0].title, "n10");
    }

    #[test]
    fn a_fuller_disk_is_said_once_and_again_only_when_fuller() {
        let mut seen = String::new();
        let g = 1_000_000_000;
        assert!(disk_message(&mut seen, 50 * g, 100 * g, 50).is_none());
        let (t, body) = disk_message(&mut seen, 9 * g, 100 * g, 9).unwrap();
        assert_eq!(t, "the disk is getting full");
        assert!(body.starts_with("9.0 GB of 100.0 GB free (9%)"), "{body}");
        assert!(disk_message(&mut seen, 9 * g, 100 * g, 9).is_none(), "once");
        assert!(disk_message(&mut seen, 12 * g, 100 * g, 12).is_none());
        assert!(
            disk_message(&mut seen, 9 * g, 100 * g, 9).is_none(),
            "still low"
        );
        let (t, _) = disk_message(&mut seen, 2 * g, 100 * g, 2).unwrap();
        assert_eq!(t, "the disk is almost full");
        assert!(disk_message(&mut seen, 5 * g, 100 * g, 5).is_none());
        assert_eq!(seen, "low");
        assert!(disk_message(&mut seen, 20 * g, 100 * g, 20).is_none());
        assert_eq!(seen, "");
        assert!(
            disk_message(&mut seen, 8 * g, 100 * g, 8).is_some(),
            "low again"
        );
    }

    #[test]
    fn a_notice_of_a_chat_opens_it() {
        let w = Waiting {
            space: "web".into(),
            agent: "codex".into(),
            id: "0199 a/b".into(),
        };
        assert_eq!(w.key(), "web/codex/0199 a/b");
        let mut web = crate::config::Web::default();
        // Without a name there is no address a phone is known to reach.
        assert_eq!(chat_link(&web, &w), "");
        web.name = "hub.example.com".into();
        web.tls_tailscale = true;
        web.listen = vec!["100.72.0.6:443".parse().unwrap()];
        assert_eq!(
            chat_link(&web, &w),
            "https://hub.example.com/space/web/codex/chat/0199%20a%2Fb"
        );
        web.listen = vec!["100.72.0.6:7180".parse().unwrap()];
        assert!(chat_link(&web, &w).starts_with("https://hub.example.com:7180/space/web/"));
        let n = Notify {
            url: "https://ntfy.sh/x".into(),
            ..Default::default()
        };
        let c = curl_config(
            &n,
            "t",
            "b",
            "raised_hand",
            "https://hub.example.com/space/web\nX-Evil: 1",
        );
        assert!(
            c.contains("header = \"Click: https://hub.example.com/space/web X-Evil: 1\"\n"),
            "{c}"
        );
        assert!(!curl_config(&n, "t", "b", "", "").contains("Click"));
    }

    #[test]
    fn a_body_never_names_a_file_for_curl() {
        let n = Notify {
            url: "https://ntfy.sh/x".into(),
            ..Default::default()
        };
        let c = curl_config(&n, "t", "@/etc/shadow\n\nApprove it", "", "");
        assert!(
            c.contains("data-raw = \"@/etc/shadow\\n\\nApprove it\""),
            "{c}"
        );
        assert!(!c.contains("data-binary") && !c.contains("\ndata ="), "{c}");
    }

    #[test]
    fn urls() {
        assert!(check_url("https://ntfy.sh/blackthorn-0123456789ab").is_ok());
        assert!(check_url("https://ntfy.example.com/hub").is_ok());
        assert!(check_url("http://100.64.0.9:8080/hub_alerts").is_ok());
        assert!(check_url("https://ntfy.sh/short").is_err());
        assert!(check_url("ftp://ntfy.sh/blackthorn-0123456789ab").is_err());
        assert!(check_url("https://ntfy.sh/").is_err());
        assert!(check_url("https://ntfy.sh/a/b").is_err());
        assert!(check_url("https://ntfy.sh/x\" -o /etc/passwd").is_err());
        assert!(check_url(&format!("https://ntfy.sh/{}", random_topic())).is_ok());
    }

    #[test]
    fn curl_config_quoting() {
        assert_eq!(quote("a \"b\" \\ c\nd"), "\"a \\\"b\\\" \\\\ c\\nd\"");
        assert_eq!(quote("x\u{7}y"), "\"xy\"");
    }

    #[test]
    fn nft_set_elements() {
        let j = r#"{"nftables":[{"metainfo":{}},{"set":{"family":"inet","name":"tried4",
            "elem":["100.72.0.3",{"elem":{"val":"100.72.0.4","expires":10}}]}}]}"#;
        assert_eq!(
            parse_set_elements(j),
            vec![
                "100.72.0.3".parse::<IpAddr>().unwrap(),
                "100.72.0.4".parse().unwrap()
            ]
        );
        assert!(parse_set_elements(r#"{"nftables":[{"set":{"name":"tried4"}}]}"#).is_empty());
    }
}
