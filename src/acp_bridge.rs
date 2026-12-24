//! `thorn _acp <key>`: like `thorn _codex`, for an agent that speaks the
//! Agent Client Protocol (ACP, version 1): Antigravity (`agy acp`), or
//! one with `acp = true` in config.toml. It runs in the space's tmux pane,
//! as the space user, starts the agent with its standard input and output
//! as the connection (JSON-RPC, a message a line), and answers the hub on
//! the same socket, with the same requests, as the Codex bridge: so the
//! hub's chat pages, Approvals and `thorn codex`-style commands work alike.
//!
//! The bridge is the agent's only client, so it keeps the chats itself, in
//! the space's home (STORE): an index, and each chat's items a line each.
//! It offers the agent neither files nor terminals of its own: the agent
//! uses its own tools, in the space, which is the sandbox. What the agent
//! asks permission for waits for an answer on the hub.

use crate::codex::{self, Ask, Chat, Feed, Item, Model, Queued, With};
use crate::paths;
use crate::render::Launch;
use crate::state::AutoAllow;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// Where the bridge keeps its chats, in the space's home.
pub const STORE: &str = ".local/share/blackthorn-acp";
/// The sign-in method to name to the agent (`authenticate`), written by
/// the hub when it signs the space in.
pub const AUTH_FILE: &str = "auth";
/// Variables for the agent's environment (NAME=value lines), written by
/// the hub when it signs the space in: Antigravity reads a Gemini API key
/// only from there.
pub const ENV_FILE: &str = "env";
/// The models and efforts the agent offered last.
const OFFER_FILE: &str = "offer.json";
/// The longest request the hub sends.
const MAX_REQUEST: u64 = 1 << 20;
/// What a running command or a message keeps while it grows.
const MAX_LIVE: usize = 64 << 10;
const MAX_TEXT: usize = 40_000;
const MAX_OUTPUT: usize = 8_000;
const MAX_DIFF: usize = 30_000;
/// The largest picture sent to the agent as such (else it is named).
const MAX_PICTURE: u64 = 8 << 20;
const QUICK: Duration = Duration::from_secs(15);
const SLOW: Duration = Duration::from_secs(90);
/// How long an agent has to stop a turn it was told to stop.
const STOP_WAIT: Duration = Duration::from_secs(15);
/// A turn may go on a long time; the bridge waits.
const TURN: Duration = Duration::from_secs(48 * 3600);
/// The most messages that wait their turn in a chat.
const MAX_QUEUE: usize = 20;
/// ACP's "authentication required" error.
const AUTH_REQUIRED: i64 = -32000;

pub fn store(home: &Path) -> PathBuf {
    home.join(STORE)
}

/// A chat, as the bridge keeps it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Session {
    id: String,
    /// What the agent called it, else the start of its first message.
    #[serde(default)]
    title: String,
    /// The name given on the hub, which wins.
    #[serde(default)]
    name: String,
    #[serde(default)]
    created: u64,
    #[serde(default)]
    updated: u64,
    #[serde(default)]
    archived: bool,
    /// The model and effort it uses, as last known.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    effort: String,
    /// Messages sent while the agent works: each goes when the turn before
    /// it ends.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    queue: Vec<Queued>,
    /// The queue waits for a person: the turn was stopped or failed, or the
    /// bridge started again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    held: bool,
}

/// One thing to choose for a chat (its model, its effort), as the agent
/// offers it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Pick {
    /// The agent's id for it (session/set_config_option); empty: the model
    /// as older agents have it (session/set_model).
    config: String,
    current: String,
    /// (value, name to show).
    options: Vec<(String, String)>,
}

impl Pick {
    fn has(&self, value: &str) -> bool {
        self.options.iter().any(|(v, _)| v == value)
    }
}

/// What can be chosen for a chat.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Choices {
    #[serde(default)]
    model: Option<Pick>,
    #[serde(default)]
    effort: Option<Pick>,
}

/// What the agent offered last, kept for the next start.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Offer {
    #[serde(default)]
    latest: Choices,
    /// The efforts each model was seen to take (an agent tells only those of
    /// the model a chat uses).
    #[serde(default)]
    efforts: BTreeMap<String, Vec<String>>,
}

impl Offer {
    fn learn(&mut self, c: &Choices) {
        self.latest = c.clone();
        if let Some(m) = &c.model {
            let efforts = c
                .effort
                .iter()
                .flat_map(|e| e.options.iter().map(|(v, _)| v.clone()))
                .collect();
            self.efforts.insert(m.current.clone(), efforts);
            self.efforts.retain(|k, _| m.has(k));
        }
    }

    fn models(&self) -> Vec<Model> {
        let Some(m) = &self.latest.model else {
            return Vec::new();
        };
        let effort = self.latest.effort.clone().unwrap_or_default();
        m.options
            .iter()
            .map(|(id, name)| Model {
                id: id.clone(),
                name: name.clone(),
                default: *id == m.current,
                efforts: self
                    .efforts
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| effort.options.iter().map(|(v, _)| v.clone()).collect()),
                default_effort: effort.current.clone(),
                images: false,
            })
            .collect()
    }
}

/// The model and effort an answer of the agent's (session/new, resume,
/// load, set_config_option) or its news offers: `configOptions`, or the
/// older `models`. None if it says nothing of them.
fn choices_of(v: &Value) -> Option<Choices> {
    let word = |v: &Value| codex::clip(v.as_str().unwrap_or(""), 200);
    if let Some(list) = v["configOptions"].as_array() {
        let find = |category: &str, ids: &[&str]| -> Option<Pick> {
            let o = list
                .iter()
                .find(|o| o["category"] == category)
                .or_else(|| {
                    list.iter()
                        .find(|o| o["id"].as_str().is_some_and(|i| ids.contains(&i)))
                })?;
            // Options, or groups of them.
            let mut options = Vec::new();
            for x in o["options"].as_array()? {
                let one = std::slice::from_ref(x);
                for x in x["options"].as_array().map_or(one, |g| g) {
                    let value = word(&x["value"]);
                    if !value.is_empty() && options.len() < 100 {
                        let name = word(&x["name"]);
                        options.push((value.clone(), if name.is_empty() { value } else { name }));
                    }
                }
            }
            Some(Pick {
                config: word(&o["id"]),
                current: word(&o["currentValue"]),
                options,
            })
            .filter(|p| !p.config.is_empty() && !p.options.is_empty())
        };
        return Some(Choices {
            model: find("model", &["model"]),
            effort: find(
                "thought_level",
                &["thought_level", "effort", "reasoning_effort", "thinking"],
            ),
        });
    }
    let list = v["models"]["availableModels"].as_array()?;
    Some(Choices {
        model: Some(Pick {
            config: String::new(),
            current: word(&v["models"]["currentModelId"]),
            options: list
                .iter()
                .take(100)
                .map(|m| (word(&m["modelId"]), word(&m["name"])))
                .filter(|(v, _)| !v.is_empty())
                .collect(),
        }),
        effort: None,
    })
}

/// One line of a chat's file: when, and the item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Line {
    pub t: u64,
    #[serde(flatten)]
    pub item: Item,
}

/// A chat's turn in progress.
#[derive(Default)]
struct Live {
    version: u64,
    working: bool,
    items: Vec<Item>,
    /// The message or thought chunks go on with (an index in `items`).
    open: Option<usize>,
    /// Each tool call as the agent has told it so far.
    tools: HashMap<String, Value>,
    notice: String,
    /// Stopped before its message went to the agent.
    stopped: bool,
    /// Which turn of the chat this is, counted from the bridge's start.
    turn: u64,
    /// The `version` whose items are in the turn's file (`keep_turns`).
    kept: u64,
}

/// A request of the agent's waiting on a person.
struct Pending {
    key: u64,
    rpc: Value,
    session: String,
    params: Value,
}

#[derive(Default)]
struct State {
    sessions: BTreeMap<String, Session>,
    live: HashMap<String, Live>,
    pending: Vec<Pending>,
    next_ask: u64,
    next_item: u64,
    version: u64,
    /// Chats the agent has open now (made, resumed or loaded since it
    /// started).
    open: HashSet<String>,
    /// Chats the agent is replaying (session/load): what it says of them is
    /// history the bridge has already.
    replaying: HashSet<String>,
    /// What can be chosen for each open chat.
    choices: HashMap<String, Choices>,
    offer: Offer,
    /// The agent told what it offers since it started.
    offered: bool,
    /// A chat opened only to hear what the agent offers: the next new chat
    /// is this one.
    spare: Option<String>,
}

impl State {
    fn live(&mut self, id: &str) -> &mut Live {
        self.version += 1;
        let v = self.version;
        let l = self.live.entry(id.to_string()).or_default();
        l.version = v;
        l
    }
}

#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
}

type Waiter = mpsc::Sender<std::result::Result<Value, RpcError>>;

struct Bridge {
    out: Mutex<ChildStdin>,
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, Waiter>>,
    state: Mutex<State>,
    workdir: String,
    dir: PathBuf,
    /// What the agent can do (`agentCapabilities`).
    caps: Mutex<Value>,
    /// Its name, for messages ("Antigravity").
    who: String,
    /// The space agent's key: its launch file says which permission
    /// requests are allowed without a person.
    key: String,
    /// When the agent was last asked what it offers (one at a time).
    asked: Mutex<u64>,
    /// Chats' files as last read (see `turns_of`).
    read: Mutex<HashMap<String, ChatRead>>,
}

impl Bridge {
    fn write(&self, v: &Value) -> Result<()> {
        let mut line = v.to_string();
        line.push('\n');
        let mut out = self.out.lock().expect("stdin lock");
        out.write_all(line.as_bytes())?;
        out.flush()?;
        Ok(())
    }

    /// A request to the agent, and its result or error.
    fn call_raw(
        &self,
        method: &str,
        params: Value,
        wait: Duration,
    ) -> std::result::Result<Value, RpcError> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        self.waiting.lock().expect("lock").insert(id, tx);
        if let Err(e) =
            self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
        {
            self.waiting.lock().expect("lock").remove(&id);
            return Err(RpcError {
                code: 0,
                message: format!("{e:#}"),
            });
        }
        match rx.recv_timeout(wait) {
            Ok(r) => r,
            Err(_) => {
                self.waiting.lock().expect("lock").remove(&id);
                Err(RpcError {
                    code: 0,
                    message: format!("no answer to {method} in time"),
                })
            }
        }
    }

    fn call(&self, method: &str, params: Value, wait: Duration) -> Result<Value> {
        self.call_raw(method, params, wait)
            .map_err(|e| anyhow::anyhow!("{}: {}", self.who, e.message))
    }

    fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    fn can(&self, what: &str) -> bool {
        let caps = self.caps.lock().expect("lock");
        match what {
            "load" => caps["loadSession"].as_bool().unwrap_or(false),
            "image" => caps["promptCapabilities"]["image"]
                .as_bool()
                .unwrap_or(false),
            w => !caps["sessionCapabilities"][w].is_null(),
        }
    }

    fn file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }

    /// What a turn in progress has said so far (see `keep_turns`).
    fn turn_file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}{TURN_FILE}"))
    }

    fn save(&self, st: &State) {
        let list: Vec<&Session> = st.sessions.values().collect();
        let Ok(text) = serde_json::to_string_pretty(&list) else {
            return;
        };
        if let Err(e) = write_kept(&self.dir.join(LIST_FILE), text.as_bytes()) {
            log(&format!("saving the chat list: {e}"));
        }
    }

    /// Adds lines to a chat's file.
    fn append(&self, id: &str, lines: &[Line]) {
        let mut text = String::new();
        for l in lines {
            if let Ok(s) = serde_json::to_string(l) {
                text.push_str(&s);
                text.push('\n');
            }
        }
        let res = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.file(id))
            .and_then(|mut f| f.write_all(text.as_bytes()));
        if let Err(e) = res {
            log(&format!("chat {}: saving: {e}", short(id)));
        }
    }
}

/// The space this bridge serves, for the journal's lines.
static SPACE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn log(msg: &str) {
    let now = humantime::format_rfc3339_seconds(std::time::SystemTime::now());
    println!("{now} {msg}");
    if let Some(key) = SPACE.get() {
        crate::sys::journal(key, msg);
    }
}

fn now() -> u64 {
    crate::state::now()
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// The end of the name of the file that holds a turn in progress.
const TURN_FILE: &str = ".turn.json";

/// A turn is in the chat's file only once it has ended; until then what
/// the agent said is in memory. So that a bridge or an agent that ends
/// midway does not take an hour's work along, each turn in progress is
/// written beside the chat every few seconds, and `recover_turns` puts
/// what it finds there into the chat when the bridge starts.
fn keep_turns(b: &Bridge) {
    let changed: Vec<(String, u64, u64, Vec<Item>)> = {
        let st = b.state.lock().expect("lock");
        st.live
            .iter()
            .filter(|(_, l)| l.working && l.kept != l.version && !l.items.is_empty())
            .map(|(id, l)| (id.clone(), l.turn, l.version, l.items.clone()))
            .collect()
    };
    for (id, turn, version, items) in changed {
        let Ok(text) = serde_json::to_string(&items) else {
            continue;
        };
        let file = b.turn_file(&id);
        let tmp = file.with_extension("new");
        if let Err(e) = std::fs::write(&tmp, text) {
            log(&format!("chat {}: keeping its turn: {e}", short(&id)));
            continue;
        }
        // Not if the turn ended meanwhile: `finish` has taken the file
        // away, and this one would be read as a turn cut short.
        let mut st = b.state.lock().expect("lock");
        match st.live.get_mut(&id) {
            Some(l) if l.working && l.turn == turn => {
                if std::fs::rename(&tmp, &file).is_ok() {
                    l.kept = version;
                }
            }
            _ => {
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
}

/// The turns a bridge that ended left in progress go into their chats,
/// each with a note that it was cut short.
fn recover_turns(b: &Bridge) {
    let Ok(dir) = std::fs::read_dir(&b.dir) else {
        return;
    };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".turn.new") {
            // A file `keep_turns` was writing when the bridge ended.
            let _ = std::fs::remove_file(entry.path());
            continue;
        }
        let Some(id) = name.strip_suffix(TURN_FILE) else {
            continue;
        };
        let items: Vec<Item> = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let mut st = b.state.lock().expect("lock");
        if st.sessions.contains_key(id) && !items.is_empty() {
            let n = next_item(&mut st);
            let t = now();
            let mut lines: Vec<Line> = items
                .into_iter()
                .map(|mut item| {
                    if item.status == "inProgress" {
                        item.status = "failed".into();
                    }
                    item.text = codex::clip(&item.text, MAX_TEXT);
                    Line { t, item }
                })
                .collect();
            lines.push(Line {
                t,
                item: Item {
                    kind: "note".into(),
                    id: format!("m{n}-end"),
                    text: format!(
                        "cut short: {} or its bridge ended before this turn did. What it had said is above.",
                        b.who
                    ),
                    ..Default::default()
                },
            });
            b.append(id, &lines);
            log(&format!("chat {}: a turn cut short was kept", short(id)));
        }
        drop(st);
        let _ = std::fs::remove_file(entry.path());
    }
}

/// The list of an agent's chats, in its directory.
const LIST_FILE: &str = "sessions.json";

/// Writes a file so that a crash or a full disk leaves a whole one: the
/// new one is on the disk before it takes the name, and the one it
/// replaces stays as NAME.bak.
fn write_kept(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!("{name}.new"));
    let bak = path.with_file_name(format!("{name}.bak"));
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    if path.exists() {
        let _ = std::fs::remove_file(&bak);
        std::fs::hard_link(path, &bak)?;
    }
    std::fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent().and_then(|d| std::fs::File::open(d).ok()) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// The chats listed in `dir`. A list that cannot be read is set aside
/// (as sessions.json.bad) and the one before it read; with neither, an
/// error rather than no chats at all, which the next save would make so.
fn load_list(dir: &Path) -> Result<Vec<Session>> {
    let main = dir.join(LIST_FILE);
    let bak = dir.join(format!("{LIST_FILE}.bak"));
    // None: no such file.
    let read = |p: &Path| -> Option<std::result::Result<Vec<Session>, String>> {
        match std::fs::read_to_string(p) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => Some(Err(e.to_string())),
            Ok(text) => Some(serde_json::from_str(&text).map_err(|e| e.to_string())),
        }
    };
    let why = match read(&main) {
        Some(Ok(list)) => return Ok(list),
        Some(Err(e)) => e,
        None => match read(&bak) {
            None => return Ok(Vec::new()),
            Some(Ok(list)) => return Ok(list),
            Some(Err(e)) => bail!(
                "the list of chats is gone and the one before it, {}, cannot be read: {e}",
                bak.display()
            ),
        },
    };
    match read(&bak) {
        Some(Ok(list)) => {
            log(&format!(
                "the list of chats could not be read ({why}): using the one before it"
            ));
            std::fs::rename(&main, dir.join(format!("{LIST_FILE}.bad")))
                .context("setting the unreadable list aside")?;
            Ok(list)
        }
        _ => bail!(
            "the list of chats, {}, cannot be read ({why}), and there is none before it. \
             The chats themselves are the .jsonl files beside it; move the list away to start \
             with an empty one",
            main.display()
        ),
    }
}

pub fn run(key: &str) -> Result<()> {
    crate::sys::die_on_panic();
    let _ = SPACE.set(key.to_string());
    let text = std::fs::read_to_string(paths::launch_file(key))?;
    let launch: Launch = toml::from_str(&text)?;
    let home = paths::space_home(key);
    let workdir = if launch.workdir.is_empty() {
        home.join("work").display().to_string()
    } else {
        launch.workdir.clone()
    };
    let dir = store(&home);
    std::fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let who = Path::new(&launch.bin)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| if n == "agy" { "Antigravity" } else { n })
        .unwrap_or("the agent")
        .to_string();
    let mut cmd = Command::new(&launch.bin);
    let env: Vec<(String, String)> = std::fs::read_to_string(dir.join(ENV_FILE))
        .map(|t| env_lines(&t))
        .unwrap_or_default();
    for (k, v) in &env {
        cmd.env(k, v);
    }
    cmd.args(&launch.args)
        .current_dir(&workdir)
        .env("HOME", &home)
        .env("SSH_AUTH_SOCK", paths::agent_socket(key))
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: prctl is async-signal-safe. The agent ends with the bridge.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("starting {}", launch.bin))?;
    let mut state = State::default();
    let list = match load_list(&dir) {
        Ok(l) => l,
        Err(e) => {
            let _ = child.kill();
            return Err(e);
        }
    };
    for mut s in list.into_iter().filter(|s| codex::id_ok(&s.id)) {
        s.held = !s.queue.is_empty();
        let last = s.queue.iter().map(|q| q.key).max().unwrap_or(0);
        state.next_item = state.next_item.max(last);
        state.sessions.insert(s.id.clone(), s);
    }
    if let Ok(text) = std::fs::read_to_string(dir.join(OFFER_FILE)) {
        state.offer = serde_json::from_str(&text).unwrap_or_default();
    }
    let bridge = Arc::new(Bridge {
        out: Mutex::new(child.stdin.take().context("agent stdin")?),
        next: AtomicU64::new(1),
        waiting: Mutex::new(HashMap::new()),
        state: Mutex::new(state),
        workdir,
        dir,
        caps: Mutex::new(Value::Null),
        who,
        key: key.to_string(),
        asked: Mutex::new(0),
        read: Mutex::new(HashMap::new()),
    });
    let stdout = child.stdout.take().context("agent stdout")?;
    let stderr = child.stderr.take().context("agent stderr")?;
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            eprintln!("{line}");
        }
    });
    {
        let b = bridge.clone();
        std::thread::spawn(move || {
            read_agent(&b, stdout);
            log(&format!("{} ended", b.who));
            keep_turns(&b);
            std::process::exit(1);
        });
    }
    recover_turns(&bridge);
    {
        let b = bridge.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(3));
            keep_turns(&b);
        });
    }
    let version = env!("CARGO_PKG_VERSION");
    let init = bridge.call(
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
            "clientInfo": {"name": "blackthorn", "title": "blackthorn", "version": version},
        }),
        Duration::from_secs(120),
    )?;
    *bridge.caps.lock().expect("lock") = init["agentCapabilities"].clone();
    log(&format!(
        "{} {} speaks ACP {}",
        init["agentInfo"]["title"]
            .as_str()
            .or_else(|| init["agentInfo"]["name"].as_str())
            .unwrap_or(&bridge.who),
        init["agentInfo"]["version"].as_str().unwrap_or(""),
        init["protocolVersion"]
    ));
    authenticate(&bridge);
    if bridge.who == "Antigravity" {
        let (bin, home, workdir, key) = (
            launch.bin.clone(),
            home.clone(),
            bridge.workdir.clone(),
            key.to_string(),
        );
        std::thread::spawn(move || remote_control(&bin, &home, &workdir, &key, &env));
    }

    let sock = paths::codex_socket(key);
    let _ = std::fs::remove_file(&sock);
    let listener =
        UnixListener::bind(&sock).with_context(|| format!("listening on {}", sock.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
    }
    log(&format!(
        "{} is ready: start and continue its chats on the hub's web page (in {})",
        bridge.who, bridge.workdir
    ));
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let b = bridge.clone();
        std::thread::spawn(move || {
            if let Err(e) = serve(&b, conn) {
                log(&format!("a request failed: {e:#}"));
            }
        });
    }
    Ok(())
}

/// NAME=value lines: names of capitals, digits and "_" (not first a
/// digit), values to the end of the line; others are skipped.
pub fn env_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| {
            !k.is_empty()
                && k.len() <= 64
                && !k.starts_with(|c: char| c.is_ascii_digit())
                && k.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                && !matches!(
                    *k,
                    "HOME" | "PATH" | "SSH_AUTH_SOCK" | "LD_PRELOAD" | "LD_LIBRARY_PATH"
                )
        })
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Names the sign-in method the hub set up, if any, to the agent.
fn authenticate(b: &Bridge) {
    let Ok(method) = std::fs::read_to_string(b.dir.join(AUTH_FILE)) else {
        return;
    };
    let method = method.trim();
    if method.is_empty() || method.len() > 100 {
        return;
    }
    match b.call("authenticate", json!({"methodId": method}), SLOW) {
        Ok(_) => log(&format!("signed in ({method})")),
        Err(e) => log(&format!("signing in ({method}): {e:#}")),
    }
}

/// What the agent says: answers, its own requests, and news.
fn read_agent(b: &Bridge, stdout: std::process::ChildStdout) {
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method = v["method"].as_str().map(str::to_string);
        match (method, v.get("id")) {
            (Some(m), Some(id)) => request(b, &m, id.clone(), v["params"].clone()),
            (Some(m), None) => {
                if m == "session/update" {
                    update(b, &v["params"]);
                }
            }
            (None, Some(id)) => {
                let Some(id) = id.as_u64() else { continue };
                if let Some(tx) = b.waiting.lock().expect("lock").remove(&id) {
                    let r = if v.get("error").is_some() {
                        Err(RpcError {
                            code: v["error"]["code"].as_i64().unwrap_or(0),
                            message: v["error"]["message"]
                                .as_str()
                                .unwrap_or("error")
                                .to_string(),
                        })
                    } else {
                        Ok(v["result"].clone())
                    };
                    let _ = tx.send(r);
                }
            }
            _ => {}
        }
    }
}

/// The home the Antigravity app's Antigravity (`agy remote-control
/// serve`) runs with, in the bridge's store: its chats, settings and
/// state apart from those of the hub's (`agy acp`). The two are separate
/// processes, each holding a chat in memory: on one chat they would each
/// go their own way. ssh reads ~/.ssh from the user's real home, not
/// $HOME, so its machines are the space's all the same.
pub const APP_HOME: &str = "app";

/// What the launch file says now: Remote Control's name, if it is on.
fn remote_wanted(key: &str) -> Option<String> {
    let text = std::fs::read_to_string(paths::launch_file(key)).ok()?;
    let l: Launch = toml::from_str(&text).ok()?;
    if !l.antigravity_remote {
        return None;
    }
    Some(if l.antigravity_name.is_empty() {
        l.rc_name
    } else {
        l.antigravity_name
    })
}

/// A file of the space's own, copied (private) where it is missing or
/// older.
fn copy_newer(from: &Path, to: &Path) -> Result<()> {
    let Ok(m) = std::fs::metadata(from) else {
        return Ok(());
    };
    let theirs = std::fs::metadata(to).and_then(|t| t.modified()).ok();
    if theirs >= m.modified().ok() && theirs.is_some() {
        return Ok(());
    }
    let tmp = to.with_extension("blackthorn");
    std::fs::copy(from, &tmp)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, to)?;
    Ok(())
}

/// Readies the app's home: the space's sign-in and settings, its rules
/// (global rules: chats from the app need not start in the work folder,
/// whose AGENTS.md they would read), and the name the app lists it under.
fn ready_app_home(home: &Path, app: &Path, name: &str) -> Result<()> {
    let cli = app.join(".gemini/antigravity-cli");
    let config = app.join(".gemini/config");
    std::fs::create_dir_all(&cli)?;
    std::fs::create_dir_all(&config)?;
    for f in ["antigravity-oauth-token", "settings.json"] {
        copy_newer(&home.join(".gemini/antigravity-cli").join(f), &cli.join(f))?;
    }
    if let Ok(rules) = std::fs::read_to_string(home.join(".gemini/GEMINI.md")) {
        let to = app.join(".gemini/GEMINI.md");
        if std::fs::read_to_string(&to).ok().as_deref() != Some(rules.as_str()) {
            std::fs::write(&to, rules)?;
        }
    }
    let path = config.join("config.json");
    let mut v: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if !v["userSettings"].is_object() {
        v["userSettings"] = json!({});
    }
    if v["userSettings"]["cliRemoteControlHostname"] != name {
        v["userSettings"]["cliRemoteControlHostname"] = json!(name);
        let tmp = config.join("config.json.blackthorn");
        std::fs::write(&tmp, serde_json::to_string_pretty(&v)?)?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, &path)?;
    }
    Ok(())
}

/// Starts `agy remote-control serve` for the app: a process of the
/// bridge's (in the space's sandbox; it ends with the space), in the work
/// folder, with the space's keys, in the app's home.
fn start_remote(
    bin: &str,
    app: &Path,
    workdir: &str,
    key: &str,
    env: &[(String, String)],
) -> Result<std::process::Child> {
    let mut cmd = Command::new(bin);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.args(["remote-control", "serve"])
        .current_dir(workdir)
        .env("HOME", app)
        .env("SSH_AUTH_SOCK", paths::agent_socket(key))
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: prctl is async-signal-safe. It ends with the bridge.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }
    let mut child = cmd.spawn()?;
    for out in [
        child
            .stdout
            .take()
            .map(|o| Box::new(o) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|o| Box::new(o) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                eprintln!("[remote control] {line}");
            }
        });
    }
    Ok(child)
}

/// Antigravity's Remote Control, for the Antigravity app: kept as the
/// launch file says, read every few seconds, so turning it on or off or
/// renaming it needs no restart (and the hub's chats go on). Started
/// again when it ends, waiting longer each time it ends soon.
fn remote_control(bin: &str, home: &Path, workdir: &str, key: &str, env: &[(String, String)]) {
    let app = store(home).join(APP_HOME);
    let mut child: Option<(std::process::Child, String)> = None;
    let (mut not_before, mut wait, mut started) = (0, 10, 0);
    loop {
        let want = remote_wanted(key);
        if let Some((c, _)) = child.as_mut() {
            if let Ok(Some(status)) = c.try_wait() {
                log(&format!(
                    "Remote Control ended ({status}); starting it again in {wait} s"
                ));
                not_before = now() + wait;
                wait = if now().saturating_sub(started) > 300 {
                    10
                } else {
                    (wait * 2).min(600)
                };
                child = None;
            }
        }
        if let Some((c, name)) = child.as_mut() {
            if want.as_deref() != Some(name.as_str()) {
                // SAFETY: a signal to our own child.
                unsafe { libc::kill(c.id() as libc::pid_t, libc::SIGTERM) };
                let _ = c.wait();
                log(if want.is_none() {
                    "Remote Control off"
                } else {
                    "Remote Control renamed: starting it again"
                });
                child = None;
                (not_before, wait) = (0, 10);
            }
        }
        if child.is_none() && now() >= not_before {
            if let Some(name) = want {
                let r = ready_app_home(home, &app, &name)
                    .and_then(|_| start_remote(bin, &app, workdir, key, env));
                match r {
                    Ok(c) => {
                        log(&format!(
                            "Remote Control on: the Antigravity app lists this space as {name}"
                        ));
                        started = now();
                        child = Some((c, name));
                    }
                    Err(e) => {
                        log(&format!(
                            "Remote Control did not start: {e:#}; trying again in {wait} s"
                        ));
                        not_before = now() + wait;
                        wait = (wait * 2).min(600);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// A request from the agent: permission waits for a person; the bridge
/// offers nothing else (no files, no terminals).
fn request(b: &Bridge, method: &str, rpc: Value, params: Value) {
    if method == "session/request_permission" {
        let session = params["sessionId"].as_str().unwrap_or("").to_string();
        // Read now, so a change on the hub needs no restart.
        let policy = std::fs::read_to_string(paths::launch_file(&b.key))
            .ok()
            .and_then(|t| toml::from_str::<Launch>(&t).ok())
            .map(|l| l.auto_allow)
            .unwrap_or_default();
        // Allowed this once, never for good: an agent that offers only
        // "always" asks a person instead.
        if let Some(option) = auto_allowed(policy, &params)
            .then(|| option_of(&params, &["allow_once"]))
            .flatten()
        {
            let outcome = json!({"outcome": "selected", "optionId": option});
            if b.write(&json!({"jsonrpc": "2.0", "id": rpc, "result": {"outcome": outcome}}))
                .is_ok()
            {
                let what = ask_of(
                    &Pending {
                        key: 0,
                        rpc: Value::Null,
                        session: session.clone(),
                        params: params.clone(),
                    },
                    &b.workdir,
                );
                let mut st = b.state.lock().expect("lock");
                let n = next_item(&mut st);
                let l = st.live(&session);
                l.items.push(Item {
                    kind: "note".into(),
                    id: format!("m{n}-auto"),
                    text: format!(
                        "allowed by itself ({}): {}",
                        if policy == AutoAllow::All {
                            "this space allows all"
                        } else {
                            "this space allows ssh and scp to its machines"
                        },
                        one_line(&what.text, 200)
                    ),
                    ..Default::default()
                });
                l.open = None;
                drop(st);
                log(&format!(
                    "chat {}: allowed by itself: {}",
                    short(&session),
                    one_line(&what.text, 200)
                ));
                return;
            }
        }
        let mut st = b.state.lock().expect("lock");
        st.next_ask += 1;
        let key = st.next_ask;
        st.live(&session);
        st.pending.push(Pending {
            key,
            rpc,
            session: session.clone(),
            params,
        });
        drop(st);
        log(&format!(
            "chat {}: {} asks permission; answer on the hub",
            short(&session),
            b.who
        ));
        return;
    }
    let _ = b.write(&json!({"jsonrpc": "2.0", "id": rpc,
        "error": {"code": -32601, "message": "blackthorn does not offer this"}}));
}

/// The text of a content block.
fn text_of(c: &Value) -> String {
    match c["type"].as_str().unwrap_or("") {
        "text" => c["text"].as_str().unwrap_or("").to_string(),
        "resource_link" => format!("[{}]", c["name"].as_str().unwrap_or("file")),
        "resource" => c["resource"]["text"].as_str().unwrap_or("").to_string(),
        "image" => "[picture]".into(),
        _ => String::new(),
    }
}

/// News of a chat from the agent.
fn update(b: &Bridge, p: &Value) {
    let id = p["sessionId"].as_str().unwrap_or("").to_string();
    if id.is_empty() {
        return;
    }
    let u = &p["update"];
    let mut st = b.state.lock().expect("lock");
    if st.replaying.contains(&id) {
        return;
    }
    match u["sessionUpdate"].as_str().unwrap_or("") {
        "agent_message_chunk" => {
            let n = next_item(&mut st);
            chunk(st.live(&id), "agent", &text_of(&u["content"]), n);
        }
        "agent_thought_chunk" => {
            let n = next_item(&mut st);
            chunk(st.live(&id), "reasoning", &text_of(&u["content"]), n);
        }
        "tool_call" | "tool_call_update" => {
            let call = u["toolCallId"].as_str().unwrap_or("").to_string();
            if call.is_empty() {
                return;
            }
            let l = st.live(&id);
            l.open = None;
            let merged = l.tools.entry(call.clone()).or_insert_with(|| json!({}));
            if let (Some(m), Some(fields)) = (merged.as_object_mut(), u.as_object()) {
                for (k, v) in fields {
                    if k != "sessionUpdate" && !v.is_null() {
                        m.insert(k.clone(), v.clone());
                    }
                }
            }
            let it = tool_item(merged);
            match l.items.iter_mut().find(|i| i.id == call) {
                Some(i) => *i = it,
                None => l.items.push(it),
            }
        }
        "plan" => {
            let l = st.live(&id);
            l.open = None;
            let it = plan_item(&u["entries"]);
            match l.items.iter_mut().find(|i| i.id == "plan") {
                Some(i) => *i = it,
                None => l.items.push(it),
            }
        }
        "session_info_update" => {
            if let Some(t) = u["title"].as_str().filter(|t| !t.trim().is_empty()) {
                let t = one_line(t, 100);
                if let Some(s) = st.sessions.get_mut(&id) {
                    s.title = t;
                }
                st.live(&id);
                b.save(&st);
            }
        }
        "config_option_update" => {
            if let Some(c) = choices_of(u) {
                learn(b, &mut st, &id, c);
                st.live(&id);
                b.save(&st);
            }
        }
        _ => {}
    }
}

/// Keeps what the agent says can be chosen for a chat, and is.
fn learn(b: &Bridge, st: &mut State, id: &str, c: Choices) {
    let current = |p: &Option<Pick>| p.as_ref().map(|p| p.current.clone()).unwrap_or_default();
    if let Some(s) = st.sessions.get_mut(id) {
        s.model = current(&c.model);
        s.effort = current(&c.effort);
    }
    let before = st.offer.clone();
    st.offer.learn(&c);
    st.offered = true;
    st.choices.insert(id.to_string(), c);
    if st.offer != before {
        let text = serde_json::to_string(&st.offer).unwrap_or_default();
        if let Err(e) = std::fs::write(b.dir.join(OFFER_FILE), text) {
            log(&format!("saving the models offered: {e}"));
        }
    }
}

/// Chooses one thing for a chat, if it is not chosen already.
fn set_choice(b: &Bridge, id: &str, what: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Ok(());
    }
    let pick = {
        let st = b.state.lock().expect("lock");
        let c = st.choices.get(id);
        c.and_then(|c| if what == "model" { &c.model } else { &c.effort }.clone())
    };
    let Some(pick) = pick else {
        bail!("{} offers no choice of {what} in this chat", b.who);
    };
    if pick.current == value {
        return Ok(());
    }
    if !pick.has(value) {
        let all: Vec<&str> = pick.options.iter().map(|(v, _)| v.as_str()).collect();
        bail!("no {what} {value} here; there is {}", all.join(", "));
    }
    let r = if pick.config.is_empty() {
        b.call(
            "session/set_model",
            json!({"sessionId": id, "modelId": value}),
            QUICK,
        )?
    } else {
        b.call(
            "session/set_config_option",
            json!({"sessionId": id, "configId": pick.config, "value": value}),
            QUICK,
        )?
    };
    let mut st = b.state.lock().expect("lock");
    let c = choices_of(&r).unwrap_or_else(|| {
        let mut c = st.choices.get(id).cloned().unwrap_or_default();
        let p = if what == "model" {
            &mut c.model
        } else {
            &mut c.effort
        };
        if let Some(p) = p {
            p.current = value.to_string();
        }
        c
    });
    learn(b, &mut st, id, c);
    Ok(())
}

/// The models the agent offers. Before it has opened a chat since it
/// started it has told none: one is opened to hear them, and kept for the
/// next new chat.
fn models(b: &Bridge) -> Vec<Model> {
    let known = || b.state.lock().expect("lock").offered;
    if !known() {
        let mut asked = b.asked.lock().expect("lock");
        if !known() && now().saturating_sub(*asked) >= 60 {
            match open_new(b, QUICK) {
                Ok(id) => b.state.lock().expect("lock").spare = Some(id),
                Err(e) => log(&format!("asking for the models: {e:#}")),
            }
            *asked = now();
        }
    }
    b.state.lock().expect("lock").offer.models()
}

fn next_item(st: &mut State) -> u64 {
    st.next_item += 1;
    st.next_item
}

/// A message or thought arriving in chunks.
fn chunk(l: &mut Live, kind: &str, text: &str, n: u64) {
    if text.is_empty() {
        return;
    }
    if let Some(i) = l
        .open
        .filter(|&i| l.items.get(i).is_some_and(|x| x.kind == kind))
    {
        let s = &mut l.items[i].text;
        if s.len() < MAX_LIVE * 4 {
            s.push_str(text);
        }
        return;
    }
    l.items.push(Item {
        kind: kind.into(),
        id: format!("m{n}"),
        text: text.to_string(),
        ..Default::default()
    });
    l.open = Some(l.items.len() - 1);
}

fn one_line(s: &str, max: usize) -> String {
    let first = s
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut t: String = first.chars().take(max).collect();
    if first.chars().count() > max {
        t.push('…');
    }
    t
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

/// A command a tool call runs, from its input: {"command": "…"} or
/// {"command": [argv]}.
fn command_of(input: &Value) -> Option<String> {
    match &input["command"] {
        Value::String(s) => Some(codex::unwrap_shell(s)),
        v @ Value::Array(_) => crate::activity::argv_text(v),
        _ => None,
    }
}

/// The lines that differ between two texts, as - and + lines.
fn diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..]
        .iter()
        .rev()
        .zip(b[pre..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let mut out = String::new();
    for l in &a[pre..a.len() - suf] {
        out.push_str(&format!("-{l}\n"));
    }
    for l in &b[pre..b.len() - suf] {
        out.push_str(&format!("+{l}\n"));
    }
    out
}

/// Whether the space's setting allows a permission request without a
/// person.
pub fn auto_allowed(policy: AutoAllow, params: &Value) -> bool {
    match policy {
        AutoAllow::Ask => false,
        AutoAllow::All => true,
        AutoAllow::Ssh => {
            let call = &params["toolCall"];
            call["kind"] == "execute"
                && command_of(&call["rawInput"])
                    .or_else(|| call["title"].as_str().map(str::to_string))
                    .is_some_and(|c| only_ssh(&c))
        }
    }
}

/// Words of a shell command line, or the operators between them.
#[derive(Debug, PartialEq)]
enum Tok {
    /// A word, and whether the shell here would expand it (a `$`, a
    /// pattern or `~` outside single quotes): what it becomes is unknown.
    Word(String, bool),
    /// | || && ; or a new line: another command follows.
    Then,
    /// A redirection that is fine: to /dev/null, or of one output to
    /// another (2>&1).
    Quiet,
    /// A redirection to or from a file here.
    File(String),
}

/// Splits a command line the way a POSIX shell would, as far as it is
/// needed to tell what runs here. None for anything that would run
/// something here besides its commands, or that it cannot follow:
/// command substitution, subshells, background jobs, here-documents,
/// `${...}`.
fn shell_words(line: &str) -> Option<Vec<Tok>> {
    let c: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut risky = false;
    let mut i = 0;
    let push = |out: &mut Vec<Tok>, word: &mut String, in_word: &mut bool, risky: &mut bool| {
        if *in_word {
            out.push(Tok::Word(std::mem::take(word), *risky));
            *in_word = false;
        }
        *risky = false;
    };
    while i < c.len() {
        let ch = c[i];
        match ch {
            '\'' => {
                let end = c[i + 1..].iter().position(|&x| x == '\'')?;
                word.extend(&c[i + 1..i + 1 + end]);
                in_word = true;
                i += end + 2;
                continue;
            }
            '"' => {
                i += 1;
                loop {
                    let x = *c.get(i)?;
                    match x {
                        '"' => break,
                        '`' => return None,
                        '$' if matches!(c.get(i + 1), Some('(') | Some('{')) => return None,
                        '$' => {
                            risky = true;
                            word.push(x);
                        }
                        '\\' => {
                            word.push(*c.get(i + 1)?);
                            i += 1;
                        }
                        _ => word.push(x),
                    }
                    i += 1;
                }
                in_word = true;
            }
            '\\' => {
                let x = *c.get(i + 1)?;
                if x != '\n' {
                    word.push(x);
                    in_word = true;
                }
                i += 1;
            }
            '`' | '(' | ')' => return None,
            '$' if matches!(c.get(i + 1), Some('(') | Some('{')) => return None,
            ' ' | '\t' => push(&mut out, &mut word, &mut in_word, &mut risky),
            '\n' | ';' => {
                push(&mut out, &mut word, &mut in_word, &mut risky);
                out.push(Tok::Then);
            }
            '|' => {
                push(&mut out, &mut word, &mut in_word, &mut risky);
                if c.get(i + 1) == Some(&'&') {
                    return None;
                }
                if c.get(i + 1) == Some(&'|') {
                    i += 1;
                }
                out.push(Tok::Then);
            }
            '&' => {
                if c.get(i + 1) != Some(&'&') {
                    return None;
                }
                push(&mut out, &mut word, &mut in_word, &mut risky);
                out.push(Tok::Then);
                i += 1;
            }
            '>' | '<' => {
                // A number right before it names the descriptor (2>).
                if in_word && word.chars().all(|d| d.is_ascii_digit()) {
                    word.clear();
                    in_word = false;
                }
                push(&mut out, &mut word, &mut in_word, &mut risky);
                let mut j = i + 1;
                if ch == '<' && matches!(c.get(j), Some('<') | Some('>')) {
                    return None;
                }
                if ch == '>' && matches!(c.get(j), Some('>') | Some('|')) {
                    j += 1;
                }
                if c.get(j) == Some(&'&') {
                    // 2>&1: one output into another.
                    j += 1;
                    let start = j;
                    while c.get(j).is_some_and(|d| d.is_ascii_digit() || *d == '-') {
                        j += 1;
                    }
                    if j == start {
                        return None;
                    }
                    out.push(Tok::Quiet);
                    i = j;
                    continue;
                }
                while matches!(c.get(j), Some(' ') | Some('\t')) {
                    j += 1;
                }
                // The file: a plain word.
                let start = j;
                while c
                    .get(j)
                    .is_some_and(|x| !matches!(x, ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>'))
                {
                    if matches!(c[j], '\'' | '"' | '\\' | '$' | '`' | '(' | ')') {
                        return None;
                    }
                    j += 1;
                }
                if j == start {
                    return None;
                }
                let target: String = c[start..j].iter().collect();
                out.push(if target == "/dev/null" {
                    Tok::Quiet
                } else {
                    Tok::File(target)
                });
                i = j;
                continue;
            }
            _ => {
                if matches!(ch, '$' | '*' | '?' | '[' | '{' | '~') {
                    risky = true;
                }
                word.push(ch);
                in_word = true;
            }
        }
        i += 1;
    }
    push(&mut out, &mut word, &mut in_word, &mut risky);
    Some(out)
}

/// A file here a command may read or write: in /tmp (where a space keeps
/// its copies), nowhere else (not its settings, keys or sign-in).
fn local_ok(path: &str) -> bool {
    path.starts_with("/tmp/") && !path.split('/').any(|p| p == "..")
}

/// ssh -o and scp -o settings that change nothing but timing and noise.
const SAFE_OPTIONS: &[&str] = &[
    "connecttimeout",
    "serveraliveinterval",
    "serveralivecountmax",
    "connectionattempts",
    "loglevel",
    "batchmode",
];

fn safe_option(kv: &str) -> bool {
    let k = kv
        .split(['=', ' '])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    SAFE_OPTIONS.contains(&k.as_str())
}

/// One ssh or scp command (its words, and whether each is expanded
/// here): plain options only, a host that names no other user, and for
/// scp, local files in /tmp alone. ssh also reads options right after the
/// host, so those count too, and so does the word that starts the
/// command for the machine: none of them may be expanded here.
fn ssh_ok(words: &[(String, bool)]) -> bool {
    let Some(((prog, _), rest)) = words.split_first() else {
        return false;
    };
    let scp = match prog.as_str() {
        "ssh" => false,
        "scp" => true,
        _ => return false,
    };
    // Flags without a value, and those taking one.
    let (flags, valued): (&str, &str) = if scp {
        ("rpqC346", "Po")
    } else {
        ("nTtqvC46", "po")
    };
    let mut i = 0;
    let mut operands: Vec<&str> = Vec::new();
    while i < rest.len() {
        let (w, risky) = &rest[i];
        if *risky {
            return false;
        }
        if let Some(f) = w.strip_prefix('-').filter(|f| !f.is_empty()) {
            let mut chars = f.chars();
            let mut ok = true;
            while let Some(x) = chars.next() {
                if flags.contains(x) {
                    continue;
                }
                if valued.contains(x) {
                    let attached: String = chars.collect();
                    let value = if attached.is_empty() {
                        i += 1;
                        match rest.get(i) {
                            Some((v, false)) => v.clone(),
                            _ => return false,
                        }
                    } else {
                        attached
                    };
                    ok = if x == 'o' {
                        safe_option(&value)
                    } else {
                        value.chars().all(|d| d.is_ascii_digit())
                    };
                    break;
                }
                ok = false;
                break;
            }
            if !ok {
                return false;
            }
            i += 1;
            continue;
        }
        operands.push(w);
        i += 1;
        // ssh: the host, then the command for the machine, as it is.
        if !scp && operands.len() == 2 {
            break;
        }
    }
    let host_ok = |h: &str| !h.is_empty() && !h.contains('@');
    if scp {
        operands.len() >= 2
            && operands.iter().all(|o| match o.split_once(':') {
                Some((h, _)) if !h.contains('/') => host_ok(h),
                _ => local_ok(o),
            })
    } else {
        operands.first().copied().is_some_and(host_ok)
    }
}

/// Whether a command line is only ssh and scp to the space's machines
/// (joined by pipes, && and the like): nothing that runs here, and no
/// file here outside /tmp. What runs on a machine is then up to the
/// access the space has there.
pub fn only_ssh(line: &str) -> bool {
    let Some(toks) = shell_words(line) else {
        return false;
    };
    let mut cmds: Vec<Vec<(String, bool)>> = vec![Vec::new()];
    for t in toks {
        match t {
            Tok::Word(w, risky) => cmds.last_mut().expect("one").push((w, risky)),
            Tok::Then => cmds.push(Vec::new()),
            Tok::Quiet => {}
            Tok::File(f) => {
                if !local_ok(&f) {
                    return false;
                }
            }
        }
    }
    cmds.retain(|c| !c.is_empty());
    !cmds.is_empty() && cmds.iter().all(|c| ssh_ok(c))
}

/// A tool call, as an item: a command, files changed, a search, or another
/// tool.
fn tool_item(v: &Value) -> Item {
    let status = match v["status"].as_str().unwrap_or("pending") {
        "completed" => "completed",
        "failed" => "failed",
        _ => "inProgress",
    };
    let title = v["title"].as_str().unwrap_or("").to_string();
    let mut texts = Vec::new();
    let mut files = Vec::new();
    let mut diffs = String::new();
    for c in v["content"].as_array().into_iter().flatten() {
        match c["type"].as_str().unwrap_or("") {
            "content" => {
                let t = text_of(&c["content"]);
                if !t.is_empty() {
                    texts.push(t);
                }
            }
            "diff" => {
                let path = c["path"].as_str().unwrap_or("?");
                let old = c["oldText"].as_str();
                files.push(format!(
                    "{} {path}",
                    if old.is_none() { "add" } else { "update" }
                ));
                diffs.push_str(&format!(
                    "--- {path}\n{}",
                    diff(old.unwrap_or(""), c["newText"].as_str().unwrap_or(""))
                ));
            }
            _ => {}
        }
    }
    let output = || {
        if !texts.is_empty() {
            return texts.join("\n");
        }
        match &v["rawOutput"] {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            o => o["output"]
                .as_str()
                .or_else(|| o["stdout"].as_str())
                .map(str::to_string)
                .unwrap_or_else(|| o.to_string()),
        }
    };
    let mut it = Item {
        id: v["toolCallId"].as_str().unwrap_or("").to_string(),
        status: status.into(),
        ..Default::default()
    };
    match v["kind"].as_str().unwrap_or("other") {
        "execute" => {
            it.kind = "command".into();
            it.text = codex::clip(
                &command_of(&v["rawInput"]).unwrap_or_else(|| title.clone()),
                MAX_OUTPUT,
            );
            it.detail = tail(&output(), MAX_OUTPUT);
            it.exit = v["rawOutput"]["exitCode"]
                .as_i64()
                .or_else(|| v["rawOutput"]["exit_code"].as_i64());
        }
        "edit" | "delete" | "move" if !files.is_empty() || v["locations"].is_array() => {
            it.kind = "files".into();
            if files.is_empty() {
                for l in v["locations"].as_array().into_iter().flatten() {
                    files.push(format!("update {}", l["path"].as_str().unwrap_or("?")));
                }
            }
            it.text = if files.is_empty() {
                title
            } else {
                files.join("\n")
            };
            it.detail = codex::clip(&diffs, MAX_DIFF);
        }
        "search" | "fetch" => {
            it.kind = "search".into();
            it.text = title;
        }
        _ => {
            it.kind = "tool".into();
            it.text = title;
            let mut d = String::new();
            if !v["rawInput"].is_null() {
                d.push_str(&format!("{}\n", v["rawInput"]));
            }
            let out = output();
            if !out.is_empty() {
                d.push_str(&format!("\n{out}"));
            }
            it.detail = codex::clip(&d, MAX_OUTPUT);
        }
    }
    it
}

/// The agent's plan, as a list.
fn plan_item(entries: &Value) -> Item {
    let lines: Vec<String> = entries
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            let mark = match e["status"].as_str().unwrap_or("") {
                "completed" => "[x]",
                "in_progress" => "[~]",
                _ => "[ ]",
            };
            format!("- {mark} {}", e["content"].as_str().unwrap_or(""))
        })
        .collect();
    Item {
        kind: "plan".into(),
        id: "plan".into(),
        text: codex::clip(&lines.join("\n"), MAX_TEXT),
        ..Default::default()
    }
}

/// One request from the hub.
fn serve(b: &Arc<Bridge>, conn: UnixStream) -> Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut line = String::new();
    BufReader::new((&conn).take(MAX_REQUEST)).read_line(&mut line)?;
    let req: Value = serde_json::from_str(&line).context("not JSON")?;
    let reply = match handle(b, &req) {
        Ok(v) => json!({"ok": v}),
        Err(e) => json!({"error": format!("{e:#}")}),
    };
    let mut out = reply.to_string();
    out.push('\n');
    (&conn).write_all(out.as_bytes())?;
    Ok(())
}

fn chat_id(req: &Value) -> Result<String> {
    let id = req["id"].as_str().unwrap_or("");
    if !codex::id_ok(id) {
        bail!("no such chat: {id}");
    }
    Ok(id.to_string())
}

fn known(b: &Bridge, id: &str) -> Result<()> {
    if !b.state.lock().expect("lock").sessions.contains_key(id) {
        bail!("no such chat: {id}");
    }
    Ok(())
}

fn handle(b: &Arc<Bridge>, req: &Value) -> Result<Value> {
    let op = req["op"].as_str().unwrap_or("");
    match op {
        "list" => Ok(serde_json::to_value(list(
            b,
            req["archived"].as_bool().unwrap_or(false),
        ))?),
        "feed" => Ok(serde_json::to_value(feed(b, req)?)?),
        "models" => Ok(serde_json::to_value(models(b))?),
        "version" => Ok(json!({"version": env!("CARGO_PKG_VERSION")})),
        "remote" => bail!("Remote Control is Codex's; {} has none", b.who),
        "new" => {
            let msg = message_of(b, req)?;
            let id = new_session(b)?;
            {
                let mut st = b.state.lock().expect("lock");
                let t = now();
                let mut s = Session {
                    id: id.clone(),
                    title: one_line(&msg.text, 80),
                    created: t,
                    updated: t,
                    ..Default::default()
                };
                if let Some(c) = st.choices.get(&id) {
                    s.model = c.model.clone().unwrap_or_default().current;
                    s.effort = c.effort.clone().unwrap_or_default().current;
                }
                st.sessions.insert(id.clone(), s);
                claim(&mut st, &id);
                b.save(&st);
            }
            if let Err(e) = deliver(b, &id, &msg) {
                // Nothing was said in it: no chat to keep.
                let mut st = b.state.lock().expect("lock");
                st.sessions.remove(&id);
                st.live.remove(&id);
                st.version += 1;
                if st.spare.is_none() && st.open.contains(&id) {
                    st.spare = Some(id);
                }
                b.save(&st);
                return Err(e);
            }
            log(&format!("chat {}: started from the hub", short(&id)));
            Ok(json!({"id": id}))
        }
        "send" => {
            let id = chat_id(req)?;
            known(b, &id)?;
            let mut msg = message_of(b, req)?;
            {
                let mut st = b.state.lock().expect("lock");
                // Not past those about to go, between two turns.
                let others = |s: &Session| !s.held && !s.queue.is_empty();
                let wait = st.sessions.get(&id).is_some_and(others);
                // A chat from before the agent last started is loaded
                // first, which can take minutes: the message waits its
                // turn meanwhile, so that this answers at once. Kept
                // waiting for an answer, the hub gave up and said it had
                // failed; sent again, it went twice.
                let cold = !st.open.contains(&id);
                if wait || cold || !claim(&mut st, &id) {
                    msg.key = next_item(&mut st);
                    let s = st.sessions.get_mut(&id).context("no such chat")?;
                    if s.queue.len() >= MAX_QUEUE {
                        bail!("{MAX_QUEUE} messages wait in this chat already");
                    }
                    s.queue.push(msg);
                    s.updated = now();
                    st.live(&id);
                    b.save(&st);
                    drop(st);
                    let b = b.clone();
                    std::thread::spawn(move || go_on(&b, &id));
                    return Ok(json!({"queued": true}));
                }
            }
            if let Err(e) = deliver(b, &id, &msg) {
                release(b, &id, "");
                return Err(e);
            }
            Ok(json!({"queued": false}))
        }
        "unqueue" => {
            let id = chat_id(req)?;
            let key = req["key"].as_u64().unwrap_or(0);
            let mut st = b.state.lock().expect("lock");
            let s = st.sessions.get_mut(&id).context("no such chat")?;
            let Some(at) = s.queue.iter().position(|q| q.key == key) else {
                bail!("that message does not wait any more");
            };
            s.queue.remove(at);
            s.held &= !s.queue.is_empty();
            st.live(&id);
            b.save(&st);
            Ok(json!({}))
        }
        "resume" => {
            let id = chat_id(req)?;
            {
                let mut st = b.state.lock().expect("lock");
                let s = st.sessions.get_mut(&id).context("no such chat")?;
                if s.queue.is_empty() {
                    bail!("no message waits in this chat");
                }
                s.held = false;
                st.live(&id);
                b.save(&st);
            }
            let b = b.clone();
            std::thread::spawn(move || go_on(&b, &id));
            Ok(json!({}))
        }
        "stop" => {
            let id = chat_id(req)?;
            let working = b
                .state
                .lock()
                .expect("lock")
                .live
                .get(&id)
                .is_some_and(|l| l.working);
            if !working {
                bail!("{} is not working in this chat", b.who);
            }
            stop(b, &id)?;
            Ok(json!({}))
        }
        "answer" => {
            let id = chat_id(req)?;
            answer(b, &id, req)?;
            Ok(json!({}))
        }
        "name" => {
            let id = chat_id(req)?;
            let name = req["name"].as_str().unwrap_or("").trim().to_string();
            if name.is_empty() {
                bail!("no name");
            }
            let mut st = b.state.lock().expect("lock");
            let Some(s) = st.sessions.get_mut(&id) else {
                bail!("no such chat: {id}");
            };
            s.name = one_line(&name, 100);
            st.live(&id);
            b.save(&st);
            Ok(json!({}))
        }
        "archive" => {
            let id = chat_id(req)?;
            known(b, &id)?;
            if b.can("close") && b.state.lock().expect("lock").open.contains(&id) {
                if let Err(e) = b.call("session/close", json!({"sessionId": id}), QUICK) {
                    log(&format!("chat {}: closing: {e:#}", short(&id)));
                }
            }
            let mut st = b.state.lock().expect("lock");
            if let Some(s) = st.sessions.get_mut(&id) {
                s.archived = true;
                s.queue.clear();
                s.held = false;
            }
            st.open.remove(&id);
            st.choices.remove(&id);
            st.live.remove(&id);
            st.version += 1;
            b.save(&st);
            Ok(json!({}))
        }
        "unarchive" => {
            let id = chat_id(req)?;
            let mut st = b.state.lock().expect("lock");
            let Some(s) = st.sessions.get_mut(&id) else {
                bail!("no such chat: {id}");
            };
            s.archived = false;
            st.version += 1;
            b.save(&st);
            Ok(json!({}))
        }
        "delete" => {
            let id = chat_id(req)?;
            known(b, &id)?;
            if b.can("delete") {
                if let Err(e) = b.call("session/delete", json!({"sessionId": id}), QUICK) {
                    log(&format!(
                        "chat {}: deleting at {}: {e:#}",
                        short(&id),
                        b.who
                    ));
                }
            }
            let mut st = b.state.lock().expect("lock");
            st.sessions.remove(&id);
            st.open.remove(&id);
            st.choices.remove(&id);
            st.live.remove(&id);
            st.pending.retain(|p| p.session != id);
            st.version += 1;
            b.save(&st);
            drop(st);
            let _ = std::fs::remove_file(b.file(&id));
            Ok(json!({}))
        }
        _ => bail!("unknown request {op:?}"),
    }
}

/// A message from the hub, checked: something to send, its files there.
fn message_of(b: &Bridge, req: &Value) -> Result<Queued> {
    let text = req["text"].as_str().unwrap_or("");
    let with: With = serde_json::from_value(req["with"].clone()).unwrap_or_default();
    if (text.trim().is_empty() && with.files.is_empty()) || text.len() > codex::MAX_MESSAGE {
        bail!("nothing to send, or too much");
    }
    for f in &with.files {
        file_of(b, f)?;
    }
    Ok(Queued {
        key: 0,
        text: text.to_string(),
        with,
    })
}

/// A file added to a message, in the space: its path and size.
fn file_of(b: &Bridge, f: &str) -> Result<(PathBuf, u64)> {
    if !codex::upload_ok(f) {
        bail!("not a file added here: {f}");
    }
    let path = Path::new(&b.workdir).join(f);
    let meta = std::fs::symlink_metadata(&path)
        .ok()
        .filter(|m| m.is_file())
        .with_context(|| format!("{f} is not there any more"))?;
    Ok((path, meta.len()))
}

/// A message for the agent: its text, then each file (a picture shown to
/// the model where the agent takes pictures, else a link to it in the
/// space).
fn prompt_of(b: &Bridge, msg: &Queued) -> Result<Value> {
    let mut prompt = Vec::new();
    if !msg.text.trim().is_empty() {
        prompt.push(json!({"type": "text", "text": msg.text}));
    }
    for f in &msg.with.files {
        let (path, size) = file_of(b, f)?;
        if codex::is_picture(f) && b.can("image") && size <= MAX_PICTURE {
            use base64::Engine;
            let data = std::fs::read(&path)?;
            prompt.push(json!({"type": "image", "mimeType": codex::picture_type(f),
                "data": base64::engine::general_purpose::STANDARD.encode(data)}));
        } else {
            prompt.push(json!({"type": "resource_link", "name": f,
                "uri": format!("file://{}", path.display())}));
        }
    }
    Ok(Value::Array(prompt))
}

/// A new chat at the agent: the spare one, if there is one.
fn new_session(b: &Bridge) -> Result<String> {
    if let Some(id) = b.state.lock().expect("lock").spare.take() {
        return Ok(id);
    }
    open_new(b, SLOW)
}

/// Opens a new chat at the agent, signing in first if it asks and the hub
/// set a way up.
fn open_new(b: &Bridge, wait: Duration) -> Result<String> {
    let params = json!({"cwd": b.workdir, "mcpServers": []});
    let r = match b.call_raw("session/new", params.clone(), wait) {
        Ok(r) => r,
        Err(e) if e.code == AUTH_REQUIRED => {
            let set =
                std::fs::read_to_string(b.dir.join(AUTH_FILE)).is_ok_and(|m| !m.trim().is_empty());
            if !set {
                bail!(
                    "{} needs signing in: sign the space in on the hub ({})",
                    b.who,
                    e.message
                );
            }
            authenticate(b);
            b.call("session/new", params, wait)?
        }
        Err(e) => bail!("{}: {}", b.who, e.message),
    };
    let id = r["sessionId"].as_str().unwrap_or("").to_string();
    if !codex::id_ok(&id) {
        bail!("{} did not start a chat", b.who);
    }
    let mut st = b.state.lock().expect("lock");
    st.open.insert(id.clone());
    st.offered = true;
    if let Some(c) = choices_of(&r) {
        learn(b, &mut st, &id, c);
    }
    Ok(id)
}

/// Opens a chat made before the agent last started: resumed, or loaded
/// (the agent replays it, which the bridge has already).
fn open_session(b: &Bridge, id: &str) -> Result<()> {
    if b.state.lock().expect("lock").open.contains(id) {
        return Ok(());
    }
    let params = json!({"sessionId": id, "cwd": b.workdir, "mcpServers": []});
    let r = if b.can("resume") {
        b.call("session/resume", params, SLOW)?
    } else if b.can("load") {
        b.state
            .lock()
            .expect("lock")
            .replaying
            .insert(id.to_string());
        let r = b.call("session/load", params, Duration::from_secs(300));
        b.state.lock().expect("lock").replaying.remove(id);
        r?
    } else {
        bail!(
            "{} cannot go on with a chat from before it last started: start a new chat",
            b.who
        );
    };
    let before = {
        let mut st = b.state.lock().expect("lock");
        st.open.insert(id.to_string());
        let s = st.sessions.get(id).cloned().unwrap_or_default();
        if let Some(c) = choices_of(&r) {
            learn(b, &mut st, id, c);
        }
        s
    };
    // The chat keeps the model it had, if the agent forgot and still has it.
    for (what, value) in [("model", &before.model), ("effort", &before.effort)] {
        if let Err(e) = set_choice(b, id, what, value) {
            log(&format!("chat {}: {what} as before: {e:#}", short(id)));
        }
    }
    Ok(())
}

/// Takes a chat for a turn, unless one is under way.
fn claim(st: &mut State, id: &str) -> bool {
    let l = st.live(id);
    if l.working {
        return false;
    }
    l.working = true;
    l.stopped = false;
    l.turn += 1;
    l.items.clear();
    l.tools.clear();
    l.open = None;
    l.notice.clear();
    true
}

/// Gives a chat up whose message did not go; what waits behind it waits for
/// a person.
fn release(b: &Bridge, id: &str, notice: &str) {
    let mut st = b.state.lock().expect("lock");
    if st.live.contains_key(id) {
        let l = st.live(id);
        l.working = false;
        l.notice = notice.to_string();
    }
    if let Some(s) = st.sessions.get_mut(id).filter(|s| !s.queue.is_empty()) {
        s.held = true;
        b.save(&st);
    }
}

/// Sends a message in a chat taken with `claim`: the agent works on it
/// until the prompt returns, in a thread of its own; the bridge keeps what
/// it says.
fn deliver(b: &Arc<Bridge>, id: &str, msg: &Queued) -> Result<()> {
    let prompt = prompt_of(b, msg)?;
    open_session(b, id)?;
    // The model first: the efforts are those it takes.
    set_choice(b, id, "model", &msg.with.model)?;
    let offered = {
        let st = b.state.lock().expect("lock");
        let effort = st.choices.get(id).and_then(|c| c.effort.as_ref());
        effort.is_some_and(|e| e.has(&msg.with.effort))
    };
    if offered || msg.with.model.is_empty() {
        set_choice(b, id, "effort", &msg.with.effort)?;
    } else if !msg.with.effort.is_empty() {
        // Chosen together, from the efforts of another model.
        log(&format!(
            "chat {}: {} has no effort {}; it keeps its own",
            short(id),
            msg.with.model,
            msg.with.effort
        ));
    }
    let turn = {
        let mut st = b.state.lock().expect("lock");
        match st.live.get(id) {
            Some(l) if !l.stopped => {}
            _ => bail!("stopped before it was sent"),
        }
        // One that waited its turn (`go_on`) and was taken back meanwhile.
        let waited = msg.key != 0;
        let still = |s: &Session| s.queue.iter().any(|q| q.key == msg.key);
        if waited && !st.sessions.get(id).is_some_and(still) {
            bail!("taken back before it was sent");
        }
        let n = next_item(&mut st);
        if let Some(s) = st.sessions.get_mut(id) {
            s.updated = now();
            if s.title.is_empty() {
                s.title = one_line(&msg.text, 80);
            }
            // It leaves the saved queue only now, as it enters the chat's
            // file: a bridge that ends before this still has it waiting.
            s.queue.retain(|q| q.key != msg.key || !waited);
        }
        b.append(
            id,
            &[Line {
                t: now(),
                item: Item {
                    kind: "user".into(),
                    id: format!("m{n}"),
                    text: codex::clip(&msg.text, MAX_TEXT),
                    files: msg.with.files.clone(),
                    ..Default::default()
                },
            }],
        );
        b.save(&st);
        st.live(id).turn
    };
    let b2 = b.clone();
    let id2 = id.to_string();
    std::thread::spawn(move || {
        let r = b2.call_raw(
            "session/prompt",
            json!({"sessionId": id2, "prompt": prompt}),
            TURN,
        );
        finish(&b2, &id2, turn, r);
        go_on(&b2, &id2);
    });
    Ok(())
}

/// Sends the next message waiting in a chat, if it is free and they may go.
fn go_on(b: &Arc<Bridge>, id: &str) {
    let msg = {
        let mut st = b.state.lock().expect("lock");
        let ready = |s: &Session| !s.held && !s.queue.is_empty();
        if !st.sessions.get(id).is_some_and(ready) || !claim(&mut st, id) {
            return;
        }
        // It stays in the queue until `deliver` has put it in the chat.
        let Some(msg) = st.sessions.get(id).and_then(|s| s.queue.first().cloned()) else {
            return;
        };
        msg
    };
    if let Err(e) = deliver(b, id, &msg) {
        log(&format!("chat {}: a queued message: {e:#}", short(id)));
        // Still waiting: held, with why. Taken back meanwhile: nothing
        // to say.
        let waits = {
            let mut st = b.state.lock().expect("lock");
            let waits = st
                .sessions
                .get_mut(id)
                .filter(|s| s.queue.iter().any(|q| q.key == msg.key))
                .map(|s| s.held = true)
                .is_some();
            b.save(&st);
            waits
        };
        release(
            b,
            id,
            &if waits {
                format!("{e:#}")
            } else {
                String::new()
            },
        );
    }
}

/// A turn ended: what it said goes to the chat's file, with how it ended
/// if not well. `turn`: which one; one given up already (`stop`) ends
/// once only, whatever the agent answers later.
fn finish(b: &Bridge, id: &str, turn: u64, r: std::result::Result<Value, RpcError>) {
    let mut st = b.state.lock().expect("lock");
    if !st.live.get(id).is_some_and(|l| l.working && l.turn == turn) {
        return;
    }
    let n = next_item(&mut st);
    let Some(l) = st.live.get_mut(id) else {
        return;
    };
    let mut items = std::mem::take(&mut l.items);
    l.working = false;
    l.stopped = false;
    l.open = None;
    l.tools.clear();
    let end = |kind: &str, text: String| Item {
        kind: kind.into(),
        id: format!("m{n}-end"),
        text,
        ..Default::default()
    };
    let how = match &r {
        Ok(v) => v["stopReason"].as_str().unwrap_or("end_turn").to_string(),
        Err(e) => {
            items.push(end("error", codex::clip(&e.message, MAX_OUTPUT)));
            l.notice = e.message.clone();
            "error".into()
        }
    };
    match how.as_str() {
        "cancelled" => items.push(end("note", "stopped".into())),
        "refusal" => items.push(end("note", format!("{} declined to go on", b.who))),
        "max_tokens" | "max_turn_requests" => items.push(end(
            "note",
            format!("{} stopped: it reached its limit ({how})", b.who),
        )),
        _ => {}
    }
    // A tool call left running when the turn ended did not finish.
    for it in &mut items {
        if it.status == "inProgress" {
            it.status = if how == "cancelled" {
                "declined"
            } else {
                "failed"
            }
            .into();
        }
        it.text = codex::clip(&it.text, MAX_TEXT);
    }
    st.pending.retain(|p| p.session != id);
    if let Some(s) = st.sessions.get_mut(id) {
        s.updated = now();
        // What waits goes on by itself only after a turn that ended well.
        s.held = how != "end_turn" && !s.queue.is_empty();
    }
    let t = now();
    let lines: Vec<Line> = items.into_iter().map(|item| Line { t, item }).collect();
    b.append(id, &lines);
    // In the chat's file now: what `keep_turns` kept of it is done with
    // (under the lock, so that it does not keep it once more).
    let _ = std::fs::remove_file(b.turn_file(id));
    st.live(id);
    b.save(&st);
    drop(st);
    log(&format!("chat {}: turn ended ({how})", short(id)));
}

/// Stops a turn: the agent is told, and what it waits on is cancelled.
fn stop(b: &Arc<Bridge>, id: &str) -> Result<()> {
    let (waiting, turn): (Vec<Pending>, u64) = {
        let mut st = b.state.lock().expect("lock");
        let (mine, rest): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut st.pending)
            .into_iter()
            .partition(|p| p.session == id);
        st.pending = rest;
        let l = st.live(id);
        l.stopped = true;
        (mine, l.turn)
    };
    for p in waiting {
        let _ = b.write(&json!({"jsonrpc": "2.0", "id": p.rpc,
            "result": {"outcome": {"outcome": "cancelled"}}}));
    }
    b.notify("session/cancel", json!({"sessionId": id}))?;
    // An agent that does not answer the stop is not waited on for ever.
    let (b, id) = (b.clone(), id.to_string());
    std::thread::spawn(move || {
        std::thread::sleep(STOP_WAIT);
        let (stuck, others) = {
            let st = b.state.lock().expect("lock");
            let at_work = |l: &Live| l.working;
            (
                st.live
                    .get(&id)
                    .is_some_and(|l| l.working && l.turn == turn),
                st.live.iter().any(|(k, l)| *k != id && at_work(l)),
            )
        };
        if !stuck {
            return;
        }
        log(&format!(
            "chat {}: {} did not stop when told",
            short(&id),
            b.who
        ));
        if others {
            // It is at work in other chats: this one is given up, for a
            // person to go on in.
            let message = format!(
                "{} did not stop when told. It may still be at this: restart the space to end it for sure.",
                b.who
            );
            finish(&b, &id, turn, Err(RpcError { code: 0, message }));
        } else {
            // Nothing else to lose: it is ended, and started anew. The
            // turn is kept, marked as cut short (`recover_turns`).
            log(&format!("ending {}, to start it anew", b.who));
            keep_turns(&b);
            std::process::exit(1);
        }
    });
    Ok(())
}

/// The option of the first kind the agent offers.
fn option_of(params: &Value, kinds: &[&str]) -> Option<String> {
    let opts = params["options"].as_array()?;
    kinds.iter().find_map(|k| {
        opts.iter()
            .find(|o| o["kind"] == *k)
            .and_then(|o| o["optionId"].as_str().map(str::to_string))
    })
}

/// Answers a permission request: accept (once), session (always, in this
/// chat as the agent sees it), decline, or cancel (and stop the turn).
fn answer(b: &Arc<Bridge>, id: &str, req: &Value) -> Result<()> {
    let key = req["ask"].as_u64().unwrap_or(0);
    let decision = req["decision"].as_str().unwrap_or("");
    let p = {
        let mut st = b.state.lock().expect("lock");
        let Some(at) = st
            .pending
            .iter()
            .position(|p| p.key == key && p.session == id)
        else {
            bail!("{} is not waiting on that any more", b.who);
        };
        let p = st.pending.remove(at);
        st.live(id);
        p
    };
    let chosen = match decision {
        "accept" => option_of(&p.params, &["allow_once", "allow_always"]),
        "session" => option_of(&p.params, &["allow_always", "allow_once"]),
        "decline" => option_of(&p.params, &["reject_once", "reject_always"]),
        _ => None,
    };
    let outcome = match chosen {
        Some(o) => json!({"outcome": "selected", "optionId": o}),
        None => json!({"outcome": "cancelled"}),
    };
    b.write(&json!({"jsonrpc": "2.0", "id": p.rpc, "result": {"outcome": outcome}}))?;
    if decision == "cancel" {
        stop(b, id)?;
    }
    log(&format!("chat {}: answered ({decision})", short(id)));
    Ok(())
}

fn ask_of(p: &Pending, workdir: &str) -> Ask {
    let call = &p.params["toolCall"];
    let title = call["title"].as_str().unwrap_or("").to_string();
    let mut a = Ask {
        key: p.key,
        ..Default::default()
    };
    let it = tool_item(call);
    match call["kind"].as_str().unwrap_or("") {
        "execute" => {
            a.kind = "command".into();
            a.text = command_of(&call["rawInput"]).unwrap_or(title);
            a.detail = format!("in {workdir}");
        }
        "edit" | "delete" | "move" => {
            a.kind = "files".into();
            a.text = title;
            a.detail = if it.detail.is_empty() {
                it.text
            } else {
                format!("{}\n\n{}", it.text, it.detail)
            };
        }
        _ => {
            a.kind = "permissions".into();
            a.text = title;
            a.detail = if call["rawInput"].is_null() {
                String::new()
            } else {
                serde_json::to_string_pretty(&call["rawInput"]).unwrap_or_default()
            };
        }
    }
    a.text = codex::clip(&a.text, MAX_OUTPUT);
    a.detail = codex::clip(&a.detail, MAX_DIFF);
    a
}

/// What a chat is doing, for the list.
fn state_of(st: &State, id: &str) -> String {
    if st.pending.iter().any(|p| p.session == id) {
        return "waiting".into();
    }
    match st.live.get(id) {
        Some(l) if l.working => "working".into(),
        Some(l) if !l.notice.is_empty() => "error".into(),
        _ => String::new(),
    }
}

fn title_of(s: &Session) -> String {
    if !s.name.is_empty() {
        s.name.clone()
    } else {
        s.title.clone()
    }
}

fn list(b: &Bridge, archived: bool) -> Vec<Chat> {
    let st = b.state.lock().expect("lock");
    let mut out: Vec<Chat> = st
        .sessions
        .values()
        .filter(|s| s.archived == archived)
        .map(|s| Chat {
            id: s.id.clone(),
            title: title_of(s),
            created: s.created,
            updated: s.updated,
            state: state_of(&st, &s.id),
        })
        .collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.updated));
    out
}

/// A chat's items in its file, a turn starting at each message sent.
/// A chat's file as last read: its size and time then, how many turns
/// came before the ones kept, and those (the latest `KEPT_TURNS`).
type ChatRead = (
    (u64, Option<std::time::SystemTime>),
    usize,
    Arc<Vec<Vec<Item>>>,
);

/// The most turns a page asks for (`feed`).
const KEPT_TURNS: usize = 500;

/// A chat's latest turns, and how many there are before them. The file
/// changes only as a turn starts or ends, while a page asks every second
/// as the agent works: read again each time, a chat of 10 MB cost a third
/// of a second under the bridge's one lock.
fn turns_of(b: &Bridge, id: &str) -> (usize, Arc<Vec<Vec<Item>>>) {
    let file = b.file(id);
    let stamp = std::fs::metadata(&file)
        .map(|m| (m.len(), m.modified().ok()))
        .unwrap_or_default();
    let mut read = b.read.lock().expect("lock");
    if let Some((was, before, turns)) = read.get(id) {
        if *was == stamp {
            return (*before, turns.clone());
        }
    }
    let mut turns = read_turns(&file);
    let before = turns.len().saturating_sub(KEPT_TURNS);
    turns.drain(..before);
    let turns = Arc::new(turns);
    // The few chats being looked at.
    if read.len() >= 4 {
        read.clear();
    }
    read.insert(id.to_string(), (stamp, before, turns.clone()));
    (before, turns)
}

fn read_turns(path: &Path) -> Vec<Vec<Item>> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut turns: Vec<Vec<Item>> = Vec::new();
    for line in text.lines() {
        let Ok(l) = serde_json::from_str::<Line>(line) else {
            continue;
        };
        if l.item.kind == "user" || turns.is_empty() {
            turns.push(Vec::new());
        }
        if let Some(t) = turns.last_mut() {
            t.push(l.item);
        }
    }
    turns
}

fn feed(b: &Bridge, req: &Value) -> Result<Feed> {
    let id = chat_id(req)?;
    let since = req["since"].as_u64().unwrap_or(0);
    let turns = usize::try_from(req["turns"].as_u64().unwrap_or(30).clamp(1, 500)).unwrap_or(30);
    // Held while the file is read: a turn that ends meanwhile would be in
    // neither.
    let st = b.state.lock().expect("lock");
    if !st.sessions.contains_key(&id) {
        bail!("no such chat: {id}");
    }
    let v = st.live.get(&id).map_or(0, |l| l.version);
    if v > 0 && v == since {
        return Ok(Feed {
            version: v,
            same: true,
            ..Default::default()
        });
    }
    let (before, all) = turns_of(b, &id);
    let skip = all.len().saturating_sub(turns);
    let mut items: Vec<Item> = all[skip..].iter().flatten().cloned().collect();
    let skip = skip + before;
    let live = st.live.get(&id);
    if let Some(l) = live.filter(|l| l.working) {
        items.extend(l.items.iter().cloned());
    }
    let session = st.sessions.get(&id).cloned().unwrap_or_default();
    Ok(Feed {
        version: live.map_or(0, |l| l.version),
        same: false,
        title: title_of(&session),
        state: state_of(&st, &id),
        items,
        more: skip > 0,
        asks: st
            .pending
            .iter()
            .filter(|p| p.session == id)
            .map(|p| ask_of(p, &b.workdir))
            .collect(),
        notice: live.map(|l| l.notice.clone()).unwrap_or_default(),
        model: session.model,
        effort: session.effort,
        queued: session.queue,
        held: session.held,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_chat_list_is_not_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let list = d.join(LIST_FILE);
        let one = r#"[{"id":"11111111-1111-4111-8111-111111111111"}]"#;
        let two = r#"[{"id":"11111111-1111-4111-8111-111111111111"},{"id":"22222222-2222-4222-8222-222222222222"}]"#;
        assert!(load_list(d).unwrap().is_empty());
        write_kept(&list, one.as_bytes()).unwrap();
        assert!(!d.join("sessions.json.bak").exists());
        write_kept(&list, two.as_bytes()).unwrap();
        assert_eq!(load_list(d).unwrap().len(), 2);
        assert_eq!(
            std::fs::read_to_string(d.join("sessions.json.bak")).unwrap(),
            one
        );
        // Cut short, as a full disk leaves it: the one before it serves,
        // and the next save does not make the broken one the spare.
        std::fs::write(&list, &two[..40]).unwrap();
        assert_eq!(load_list(d).unwrap().len(), 1);
        assert!(d.join("sessions.json.bad").exists() && !list.exists());
        assert_eq!(load_list(d).unwrap().len(), 1);
        write_kept(&list, two.as_bytes()).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("sessions.json.bak")).unwrap(),
            one
        );
        // Both broken: an error, not "no chats".
        std::fs::write(&list, "[{").unwrap();
        std::fs::write(d.join("sessions.json.bak"), "").unwrap();
        assert!(load_list(d).is_err());
        std::fs::remove_file(&list).unwrap();
        assert!(load_list(d).is_err());
    }

    #[test]
    fn ssh_alone_is_allowed() {
        for ok in [
            "ssh t1 uptime",
            "ssh frakw-baobab-100 'cat /srv/develope-space/lab/android/ui.py'",
            "ssh -o ConnectTimeout=5 -T fig 'sudo -n git -C /root/x status -sb && echo \"--- LOG ---\"'",
            "ssh fig 'ls $HOME' 2>&1",
            "ssh a 'tar cf - -C /x dir' | ssh b 'tar xf - -C /y'",
            "scp fig:/etc/hosts /tmp/copies/",
            "scp -r /tmp/copies/site fig:/srv/site && ssh fig 'ls /srv/site' >/dev/null",
            "ssh frakw-baobab-101 'powershell -NoProfile -Command \"Get-ChildItem D:\\blackthorn\"'",
            "ssh fig cat /etc/os-release > /tmp/copies/os",
        ] {
            assert!(only_ssh(ok), "{ok}");
        }
        for no in [
            "curl https://example.com",
            "ssh fig uptime; rm -rf ~",
            "ssh fig \"echo $(id)\"",
            "ssh fig \"echo `id`\"",
            "ssh fig uptime > ~/.gemini/antigravity-cli/settings.json",
            "scp fig:/x ~/.gemini/x",
            "scp fig:/x /tmp/../home/x",
            "ssh -o ProxyCommand=sh fig true",
            "ssh -oProxyCommand=sh fig true",
            "ssh -F /tmp/x fig true",
            "ssh -L 80:x:80 fig",
            "ssh -A fig",
            "ssh root@fig true",
            "ssh fig uptime &",
            "ssh fig 'bash -s' <<EOF\nx\nEOF",
            "ssh fig true | tee /tmp/x",
            "FOO=1 ssh fig true",
            "(ssh fig true)",
            "ssh fig \"${HOME}\"",
            "ssh fig -oProxyCommand=sh true",
            "ssh fig \"echo $USER\"",
            "ssh $HOST true",
            "ssh fig $CMD",
            "ssh fig \"$CMD\" x",
            "scp fig:/x /tmp/$NAME",
            "ssh",
            "ssh fig 'unclosed",
            "",
        ] {
            assert!(!only_ssh(no), "{no}");
        }
        let ask = |cmd: &str| json!({"toolCall": {"kind": "execute", "title": cmd, "rawInput": {"command": cmd}}});
        assert!(auto_allowed(AutoAllow::Ssh, &ask("ssh t1 uptime")));
        assert!(!auto_allowed(AutoAllow::Ssh, &ask("rm -rf /tmp/x")));
        assert!(!auto_allowed(AutoAllow::Ask, &ask("ssh t1 uptime")));
        assert!(auto_allowed(AutoAllow::All, &ask("rm -rf /tmp/x")));
        let edit = json!({"toolCall": {"kind": "edit", "title": "ssh t1 uptime"}});
        assert!(
            !auto_allowed(AutoAllow::Ssh, &edit),
            "a file edit still asks"
        );
    }

    #[test]
    fn chunks_join_until_something_else() {
        let mut l = Live::default();
        chunk(&mut l, "agent", "Hel", 1);
        chunk(&mut l, "agent", "lo", 2);
        chunk(&mut l, "reasoning", "hmm", 3);
        assert_eq!(l.items.len(), 2);
        assert_eq!(l.items[0].text, "Hello");
        l.open = None;
        chunk(&mut l, "agent", "again", 4);
        assert_eq!(l.items.len(), 3);
        assert_eq!(l.items[2].id, "m4");
    }

    #[test]
    fn tool_calls() {
        let c = tool_item(
            &json!({"toolCallId": "t1", "kind": "execute", "status": "completed",
            "title": "Run ls", "rawInput": {"command": "ls -la"},
            "content": [{"type": "content", "content": {"type": "text", "text": "a\nb"}}]}),
        );
        assert_eq!(
            (c.kind.as_str(), c.text.as_str(), c.detail.as_str()),
            ("command", "ls -la", "a\nb")
        );
        assert_eq!(c.status, "completed");
        let f = tool_item(
            &json!({"toolCallId": "t2", "kind": "edit", "status": "in_progress",
            "content": [{"type": "diff", "path": "/w/a.txt", "oldText": "x\ny\nz", "newText": "x\nY\nz"}]}),
        );
        assert_eq!(f.kind, "files");
        assert_eq!(f.text, "update /w/a.txt");
        assert_eq!(f.detail, "--- /w/a.txt\n-y\n+Y\n");
        assert_eq!(f.status, "inProgress");
        let n = tool_item(&json!({"toolCallId": "t3", "kind": "edit",
            "content": [{"type": "diff", "path": "/w/new", "newText": "hi"}]}));
        assert_eq!(n.text, "add /w/new");
        let s = tool_item(&json!({"toolCallId": "t4", "kind": "fetch", "title": "example.com"}));
        assert_eq!(
            (s.kind.as_str(), s.text.as_str()),
            ("search", "example.com")
        );
        let o = tool_item(
            &json!({"toolCallId": "t5", "kind": "read", "title": "Read a.txt",
            "rawInput": {"path": "a.txt"}}),
        );
        assert_eq!(o.kind, "tool");
        assert!(o.detail.contains("a.txt"));
    }

    #[test]
    fn permission_options() {
        let p = json!({"options": [
            {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
            {"optionId": "always", "name": "Always", "kind": "allow_always"},
            {"optionId": "no", "name": "Reject", "kind": "reject_once"}]});
        assert_eq!(
            option_of(&p, &["allow_once", "allow_always"]).as_deref(),
            Some("yes")
        );
        assert_eq!(
            option_of(&p, &["allow_always", "allow_once"]).as_deref(),
            Some("always")
        );
        assert_eq!(
            option_of(&p, &["reject_once", "reject_always"]).as_deref(),
            Some("no")
        );
        let only = json!({"options": [{"optionId": "ok", "name": "OK", "kind": "allow_once"}]});
        assert_eq!(
            option_of(&only, &["allow_always", "allow_once"]).as_deref(),
            Some("ok")
        );
        assert_eq!(option_of(&only, &["reject_once", "reject_always"]), None);
    }

    #[test]
    fn asks() {
        let p = Pending {
            key: 3,
            rpc: json!(7),
            session: "s".into(),
            params: json!({"sessionId": "s", "toolCall": {"toolCallId": "t", "kind": "execute",
                "title": "Run", "rawInput": {"command": "bash -lc 'rm -rf /tmp/x'"}},
                "options": []}),
        };
        let a = ask_of(&p, "/w");
        assert_eq!(
            (a.kind.as_str(), a.text.as_str(), a.detail.as_str()),
            ("command", "rm -rf /tmp/x", "in /w")
        );
        let mut st = State::default();
        st.pending.push(p);
        assert_eq!(state_of(&st, "s"), "waiting");
        assert_eq!(state_of(&st, "other"), "");
    }

    #[test]
    fn models_and_efforts_offered() {
        let v = json!({"sessionId": "s", "configOptions": [
            {"id": "mode", "category": "mode", "type": "select", "currentValue": "a",
             "options": [{"value": "a", "name": "A"}]},
            {"id": "m", "category": "model", "type": "select", "currentValue": "pro",
             "options": [{"group": "g", "name": "G", "options": [
                {"value": "pro", "name": "Pro"}, {"value": "flash", "name": "Flash"}]}]},
            {"id": "t", "category": "thought_level", "type": "select", "currentValue": "high",
             "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]}]});
        let c = choices_of(&v).unwrap();
        let mut o = Offer::default();
        o.learn(&c);
        // Flash turns out to take one effort only.
        let mut flash = c.clone();
        flash.model.as_mut().unwrap().current = "flash".into();
        flash.effort.as_mut().unwrap().options.truncate(1);
        o.learn(&flash);
        let m = o.models();
        assert_eq!(m.len(), 2);
        assert_eq!((m[0].id.as_str(), m[0].name.as_str()), ("pro", "Pro"));
        assert_eq!(m[0].efforts, ["low", "high"]);
        assert_eq!(m[1].efforts, ["low"]);
        assert!(m[1].default && !m[0].default);
        // As older agents say it.
        let old = json!({"models": {"currentModelId": "x",
            "availableModels": [{"modelId": "x", "name": "X"}]}});
        let m = choices_of(&old).unwrap().model.unwrap();
        assert!(m.config.is_empty() && m.has("x"));
        assert_eq!(choices_of(&json!({"sessionId": "s"})), None);
    }

    #[test]
    fn one_turn_at_a_time() {
        let mut st = State::default();
        assert!(claim(&mut st, "s"));
        assert!(!claim(&mut st, "s"));
        st.live("s").working = false;
        assert!(claim(&mut st, "s"));
    }

    #[test]
    fn turns_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let line = |kind: &str, text: &str| {
            serde_json::to_string(&Line {
                t: 1,
                item: Item {
                    kind: kind.into(),
                    text: text.into(),
                    ..Default::default()
                },
            })
            .unwrap()
        };
        let text = [
            line("user", "one"),
            line("agent", "1"),
            line("user", "two"),
            line("command", "ls"),
            line("agent", "2"),
            "not json".to_string(),
        ]
        .join("\n");
        std::fs::write(&path, text).unwrap();
        let turns = read_turns(&path);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[1].len(), 3);
        assert_eq!(turns[1][1].text, "ls");
    }

    #[test]
    fn plans_and_lines() {
        let p = plan_item(&json!([{"content": "read", "status": "completed"},
            {"content": "write", "status": "in_progress"}, {"content": "test", "status": "pending"}]));
        assert_eq!(p.text, "- [x] read\n- [~] write\n- [ ] test");
        assert_eq!(one_line("\n  Fix the build \nmore", 100), "Fix the build");
        assert_eq!(diff("a\nb", "a\nb\nc"), "+c\n");
    }
    #[test]
    fn env_lines_keep_plain_names() {
        let v = env_lines("GEMINI_API_KEY=abc=def\nPATH=/x\nlower=1\n1X=2\n# c\nA_1=\n");
        assert_eq!(
            v,
            vec![
                ("GEMINI_API_KEY".to_string(), "abc=def".to_string()),
                ("A_1".to_string(), String::new())
            ]
        );
    }
}
