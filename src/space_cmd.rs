//! thorn new / rm / rename / start / stop / restart / attach / login / ls /
//! connect / disconnect: the CLI side of the space operations in `ops`.

use crate::agents::SignIn;
use crate::bridge::At;
use crate::ops::{self, Action, NewSpace};
use crate::{ctx, paths, sys};
use anyhow::{bail, Context, Result};
use std::os::unix::process::CommandExt;
use std::process::Command;

pub fn new(o: NewSpace) -> Result<()> {
    let done = ops::space_new(o)?;
    let name = done.name;
    let (_, state) = ctx::read_only()?;
    let s = state.space(&name)?;
    let t = crate::state::now();
    let m = s.machines.first().context("the space has no machine")?;
    println!(
        "created space {name}: {} on {}, logs in as {} (Remote Control name {})",
        s.agents_text(),
        m.host,
        m.tier(t),
        s.rc_name,
    );
    match &m.root {
        Some(r) if r.active(t) => match r.until {
            Some(u) => println!(
                "it has root there until {} UTC, then logs in as {}",
                ops::rfc3339(u),
                m.access
            ),
            None => println!("it has root there until taken back: sudo thorn root {name} --off"),
        },
        _ => {}
    }
    println!("to let it work on more machines: sudo thorn connect {name} HOST");
    for n in &done.notes {
        println!("note: {n}");
    }
    let several = s.agents.len() > 1;
    let (cfg, _) = ctx::read_only()?;
    for r in &s.agents {
        let flag = if several {
            format!(" --agent {}", r.agent)
        } else {
            String::new()
        };
        if ops::logged_in(&cfg, r) {
            println!(
                "{} is running; open it with: sudo thorn attach {name}{flag}",
                r.agent
            );
        } else if sign_in(r) == SignIn::DeviceCode {
            println!("\nnext: sign Codex in (once; it starts right after), with a device code:");
            println!("  sudo thorn login {name}{flag}");
            println!("or an OpenAI API key, read from standard input:");
            println!("  sudo thorn login {name}{flag} --api-key");
        } else if sign_in(r) == SignIn::GoogleLink {
            println!(
                "\nnext: sign Antigravity in (once; it starts right after), with a Google account:"
            );
            println!("  sudo thorn login {name}{flag}");
            println!("or a Gemini API key, read from standard input:");
            println!("  sudo thorn login {name}{flag} --api-key");
        } else {
            println!("\nnext: sign {} in (once; it starts right after):", r.agent);
            println!("  sudo thorn login {name}{flag}");
        }
    }
    Ok(())
}

/// Whose chats `thorn chat` is about.
pub enum Whose {
    /// Claude's, which the hub reads off its transcripts and terminal:
    /// the one named, of a space with several.
    Claude(Option<String>),
    /// Those of this agent behind a bridge.
    Bridged(String),
}

/// Whose chats `thorn chat` is about: `agent` if named, else the space's
/// Claude, else its only agent behind a bridge.
pub fn chat_agent(space: &str, agent: Option<&str>) -> Result<Whose> {
    let (cfg, state) = ctx::read_only()?;
    let s = state.space(space)?;
    let claude = |a: &str| cfg.drive(a) == crate::agents::Drive::ClaudeTmux;
    match agent {
        Some(a) if !s.has(a) => bail!(
            "space {space} runs no {a}; it runs {}",
            s.agents
                .iter()
                .map(|r| r.agent.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Some(a) if claude(a) => Ok(Whose::Claude(Some(a.to_string()))),
        Some(a) if cfg.bridged(a) => Ok(Whose::Bridged(a.to_string())),
        Some(a) => bail!(
            "{a} has no chats on the hub: it works in its terminal (sudo thorn attach {space} --agent {a})"
        ),
        None if s.agents.iter().any(|r| claude(&r.agent)) => Ok(Whose::Claude(None)),
        None => Ok(Whose::Bridged(crate::bridge::only(space)?)),
    }
}

/// How one of a space's agents is signed in (the hub signs in its own
/// agents alone).
fn sign_in(r: &crate::state::Run) -> SignIn {
    crate::agents::built_in(&r.agent)
        .map(|a| a.sign_in)
        .unwrap_or_default()
}

/// What `runuser` is told so that a sign-in run at root's terminal gets a
/// terminal of its own: a program running as a space's user could push
/// keys into the one it is given (TIOCSTI), for root's shell to read once
/// it has ended. Nothing when this is no terminal (a key or a code piped
/// in).
fn own_terminal() -> &'static [&'static str] {
    use std::io::IsTerminal as _;
    if std::io::stdin().is_terminal() {
        &["--pty"]
    } else {
        &[]
    }
}

/// An agent signed in with a command of its own (OpenCode, Grok, an ACP
/// agent of config.toml): that command at this terminal, as the space's
/// user; or an API key read from standard input, where it takes one.
fn shown_login(
    name: &str,
    s: &crate::state::Run,
    cfg: &crate::config::Config,
    spec: &crate::agents::AgentSpec,
    api_key: bool,
) -> Result<()> {
    if api_key {
        if !spec.takes_key() {
            bail!(
                "{} takes no API key from the hub: sudo thorn login {name} --agent {}",
                spec.title,
                s.agent
            );
        }
        let key = crate::seal::read_password("API key (not shown): ")?;
        ops::login_api_key(name, Some(&s.agent), &key)?;
        println!("signed in; {} of space {name} is starting", spec.title);
        return Ok(());
    }
    let c = ops::login_command(cfg, s)?;
    println!(
        "Signing in {} of space {name} with its own sign-in ({} {}). Answer what it asks.\n",
        spec.title,
        c.bin.display(),
        c.args.join(" ")
    );
    let status = Command::new("runuser")
        .args(["-u", &s.user()])
        .args(own_terminal())
        .args(["--", "env"])
        .args(c.env.iter().map(|(k, v)| format!("{k}={v}")))
        .arg(format!("HOME={}", s.home().display()))
        .arg(&c.bin)
        .args(&c.args)
        .current_dir(s.workdir())
        .status()
        .with_context(|| format!("running {}", c.bin.display()))?;
    if !status.success() {
        bail!("sign-in did not complete");
    }
    ops::start_after_login(name, &s.agent)?;
    println!("\n{} of space {name} is running", spec.title);
    Ok(())
}

pub fn login(name: &str, agent: Option<&str>, api_key: bool) -> Result<()> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    let sp = state.space(name)?.clone();
    // An API key is for the agent that takes one.
    let keyed = sp
        .agents
        .iter()
        .find(|r| cfg.spec(&r.agent).is_some_and(|a| a.takes_key()))
        .map(|r| r.agent.as_str());
    let agent = agent.or(if api_key { keyed } else { None });
    let s = sp.pick(agent)?.clone();
    if let Some(spec) = cfg.spec(&s.agent).filter(|a| a.sign_in == SignIn::Shown) {
        return shown_login(name, &s, &cfg, &spec, api_key);
    }
    if sign_in(&s) == SignIn::DeviceCode {
        return codex_login(name, &s, &cfg, api_key);
    }
    if sign_in(&s) == SignIn::GoogleLink {
        return antigravity_login(name, &s.agent, api_key);
    }
    if api_key {
        bail!("{} does not sign in with an API key", s.agent);
    }
    if !sign_in(&s).by_hub() {
        bail!(
            "{} signs in on its own terminal: sudo thorn attach {name} --agent {}",
            s.agent,
            s.agent
        );
    }
    let user = s.user();
    let home = s.home();
    println!("Signing in Claude of space {name}. Open the link it prints on any device, then paste the code here.\n");
    let status = Command::new("runuser")
        .args(["-u", &user])
        .args(own_terminal())
        .args(["--", "env"])
        .arg(format!("HOME={}", home.display()))
        .arg("DISABLE_AUTOUPDATER=1")
        .arg(&cfg.claude_bin)
        .args(["auth", "login", "--claudeai"])
        .current_dir(s.workdir())
        .status()
        .context("running claude auth login")?;
    if !status.success() {
        bail!("sign-in did not complete");
    }
    ops::start_after_login(name, &s.agent)?;
    println!(
        "\nClaude of space {name} is running; it appears in Remote Control as {}",
        sp.rc_name
    );
    Ok(())
}

/// Codex: `codex login --device-auth` at this terminal (it prints a page
/// and a code), or an API key read from standard input.
fn codex_login(
    name: &str,
    s: &crate::state::Run,
    cfg: &crate::config::Config,
    api_key: bool,
) -> Result<()> {
    if api_key {
        let key = crate::seal::read_password("OpenAI API key (not shown): ")?;
        ops::login_api_key(name, Some(&s.agent), &key)?;
        println!("signed in; Codex of space {name} is starting");
        return Ok(());
    }
    let user = s.user();
    let home = s.home();
    println!(
        "Signing in Codex of space {name}: open the page it prints on any device and enter the code.\n"
    );
    let status = Command::new("runuser")
        .args(["-u", &user])
        .args(own_terminal())
        .args(["--", "env"])
        .arg(format!("HOME={}", home.display()))
        .arg(&cfg.codex_bin)
        .args(["login", "--device-auth"])
        .current_dir(s.workdir())
        .status()
        .context("running codex login")?;
    if !status.success() {
        bail!("sign-in did not complete");
    }
    ops::start_after_login(name, &s.agent)?;
    println!("\nCodex of space {name} is running");
    Ok(())
}

/// Antigravity: a Google account (the hub runs the sign-in; this prints its
/// page and takes the code it gives), or an API key read from standard
/// input.
fn antigravity_login(name: &str, agent: &str, api_key: bool) -> Result<()> {
    if api_key {
        let key = crate::seal::read_password("Gemini API key (not shown): ")?;
        ops::login_api_key(name, Some(agent), &key)?;
        println!("signed in; Antigravity of space {name} is starting");
        return Ok(());
    }
    let started = ops::login_start(name, Some(agent))?;
    println!("Signing in Antigravity of space {name}. Open this page on any device and sign in with Google:\n");
    println!("{}\n", sys::for_terminal(&started.url));
    print!("Then paste the code it shows: ");
    std::io::Write::flush(&mut std::io::stdout())?;
    let mut code = String::new();
    std::io::stdin().read_line(&mut code)?;
    if let Err(e) = ops::login_finish(name, Some(agent), code.trim()) {
        ops::login_cancel(&sp_key(name, agent)?);
        return Err(e);
    }
    println!("\nAntigravity of space {name} is running");
    Ok(())
}

/// The key of a space's agent.
fn sp_key(name: &str, agent: &str) -> Result<String> {
    let (_, state) = ctx::read_only()?;
    Ok(state.space(name)?.pick(Some(agent))?.key.clone())
}

pub fn rm(name: &str, purge: bool, purge_data: bool) -> Result<()> {
    match ops::space_rm(name, purge, purge_data)? {
        Some(dest) => println!(
            "removed space {name}; its files (including conversations) are in {}",
            dest.display()
        ),
        None => println!("removed space {name} and its files"),
    }
    Ok(())
}

pub fn rename(old: &str, new: &str, rc_name: Option<String>) -> Result<()> {
    let restarted = ops::space_rename(old, new, rc_name)?;
    println!("renamed space {old} to {new}");
    if restarted {
        println!("restarted it so Remote Control shows the new name");
        println!(
            "the old name stays in the Claude app's list of environments, offline, \
             until Anthropic clears it"
        );
    }
    Ok(())
}

pub fn control(action: Action, names: &[String], all: bool, agent: Option<&str>) -> Result<()> {
    if names.is_empty() && !all {
        bail!("name a space, or use --all");
    }
    for line in ops::space_control(action, names, agent)? {
        println!("{line}");
    }
    Ok(())
}

pub fn attach(name: &str, agent: Option<&str>) -> Result<()> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?.pick(agent)?;
    let sock = paths::tmux_socket(&s.key);
    if !sock.exists() {
        bail!(
            "{} of space {name} is not running; start it with: sudo thorn start {name}",
            s.agent
        );
    }
    println!("attaching to {name}; leave with Ctrl-b then d (the space keeps running)");
    // As the space's user, on a terminal of its own (--pty): the server is
    // the space's, and a tmux server can make its client write files, and
    // could push keys into the terminal it is given (TIOCSTI) for root's
    // shell to read once you detach.
    let err = Command::new("runuser")
        .args(["-u", &paths::unix_user(&s.key), "--pty", "--", "tmux", "-S"])
        .arg(&sock)
        .args(["attach", "-t", "main"])
        .exec();
    Err(err).context("running tmux")
}

pub fn screen(name: &str, agent: Option<&str>) -> Result<()> {
    print!("{}", sys::for_terminal(&ops::space_screen(name, agent)?));
    Ok(())
}

pub fn send(
    name: &str,
    agent: Option<&str>,
    text: Option<&str>,
    key: Option<&str>,
    no_enter: bool,
) -> Result<()> {
    if text.is_none() && key.is_none() {
        bail!("give text to type, or --key");
    }
    ops::space_send(name, agent, text, key, text.is_some() && !no_enter)
}

/// thorn agent ls: a space's agents and how each stands.
pub fn agent_ls(name: &str) -> Result<()> {
    let o = ops::overview(false)?;
    let s = o
        .spaces
        .iter()
        .find(|s| s.name == name)
        .with_context(|| format!("no space named {name:?} (thorn ls lists them)"))?;
    let mut rows = vec![vec!["AGENT".to_string(), "STATE".into(), "MEMORY".into()]];
    for a in &s.agents {
        rows.push(vec![
            agent_label(&a.agent, s.mode),
            a.state.clone(),
            a.memory_mb
                .map(|m| format!("{m} MB"))
                .unwrap_or_else(|| "-".into()),
        ]);
    }
    print_table(&rows);
    Ok(())
}

pub fn agent_add(name: &str, agent: &str, account: Option<&str>) -> Result<()> {
    println!("{}", ops::agent_add(name, agent, account)?);
    Ok(())
}

pub fn agent_rename(name: &str, agent: &str, to: &str) -> Result<()> {
    let new = ops::agent_rename(name, agent, to)?;
    println!("{agent} of {name} is {new} now");
    Ok(())
}

pub fn agent_mail(name: &str, state: Option<&str>) -> Result<()> {
    if let Some(state) = state {
        let on = state == "on";
        let changed = ops::space_set_mail(name, on)?;
        println!(
            "{name}: its agents {}{}",
            if on {
                "have mailboxes"
            } else {
                "have no mailboxes"
            },
            if changed { "" } else { " (as before)" }
        );
        return Ok(());
    }
    let letters = ops::mail_list(name)?;
    if letters.is_empty() {
        println!("no letters in {name}");
    }
    let now = crate::state::now();
    for l in letters {
        println!(
            "\n{} -> {}  {} ago  {}\n{}",
            l.from,
            l.to,
            ago(now.saturating_sub(l.date)),
            sys::for_terminal(&l.subject),
            sys::for_terminal(&l.body)
        );
    }
    Ok(())
}

pub fn agent_share_chats(name: &str, on: bool) -> Result<()> {
    let changed = ops::space_set_share_chats(name, on)?;
    println!(
        "{name}: its agents {}{}",
        if on {
            "may read each other's chats"
        } else {
            "do not read each other's chats"
        },
        if changed { "" } else { " (as before)" }
    );
    Ok(())
}

pub fn agent_rm(name: &str, agent: &str, purge: bool) -> Result<()> {
    match ops::agent_rm(name, agent, purge)? {
        Some(dest) => println!(
            "{name} no longer runs {agent}; its files (sign-in, chats) are in {}",
            dest.display()
        ),
        None => println!("{name} no longer runs {agent}; its files are deleted"),
    }
    Ok(())
}

pub fn ls() -> Result<()> {
    let o = ops::overview(false)?;
    if o.spaces.is_empty() {
        println!("no spaces; create one with: sudo thorn new <host>");
        return Ok(());
    }
    let mut rows = vec![vec![
        "NAME".to_string(),
        "MACHINES".into(),
        "AGENTS".into(),
        "LOGINS".into(),
        "STATE".into(),
        "REMOTE CONTROL".into(),
        "CAN REACH".into(),
        "MEMORY".into(),
    ]];
    for s in &o.spaces {
        let logins: Vec<String> = s
            .machines
            .iter()
            .map(|m| {
                let how = match &m.root {
                    Some(r) if r.ask => format!("{}, root on approval", m.access),
                    Some(r) => match r.until {
                        Some(u) => format!(
                            "root ({} left), then {}",
                            ops::describe_left(u, crate::state::now()),
                            m.access
                        ),
                        None => "root".into(),
                    },
                    None => m.access.to_string(),
                };
                if s.machines.len() == 1 {
                    how
                } else {
                    format!("{}: {how}", m.host)
                }
            })
            .collect();
        rows.push(vec![
            s.name.clone(),
            s.machines
                .iter()
                .map(|m| m.host.as_str())
                .collect::<Vec<_>>()
                .join(","),
            s.agents
                .iter()
                .map(|a| agent_label(&a.agent, s.mode))
                .collect::<Vec<_>>()
                .join(","),
            logins.join("; "),
            s.state.clone(),
            remote_column(s),
            if s.reachable.is_empty() {
                "nothing".into()
            } else {
                s.reachable.join(",")
            },
            s.memory_mb
                .map(|m| format!("{m} MB"))
                .unwrap_or_else(|| "-".into()),
        ]);
    }
    print_table(&rows);
    Ok(())
}

/// Which company's app reaches the space: Claude's Remote Control under
/// its name, Codex's when on, or "local only" for a Claude without it.
fn remote_column(s: &ops::SpaceView) -> String {
    let mut out = Vec::new();
    if s.has(crate::config::CLAUDE) {
        out.push(if s.remote_control {
            format!("claude app: {}", s.rc_name)
        } else {
            "local only".to_string()
        });
    }
    if s.codex_remote {
        out.push("codex app".to_string());
    }
    if out.is_empty() {
        "-".to_string()
    } else {
        out.join("; ")
    }
}

pub fn agent_label(agent: &str, mode: crate::state::Mode) -> String {
    if crate::agents::kind(agent) == crate::config::CLAUDE && mode == crate::state::Mode::Single {
        format!("{agent} (single)")
    } else {
        agent.to_string()
    }
}

pub fn print_table(rows: &[Vec<String>]) {
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..cols)
        .map(|c| {
            rows.iter()
                .map(|r| r.get(c).map_or(0, |s| s.chars().count()))
                .max()
                .unwrap_or(0)
        })
        .collect();
    for r in rows {
        let line: Vec<String> = r
            .iter()
            .enumerate()
            .map(|(i, cell)| format!("{cell:<w$}", w = widths[i]))
            .collect();
        println!("{}", line.join("  ").trim_end());
    }
}

pub fn chat_ls(space: &str) -> Result<()> {
    let chats = ops::chat_list(space)?;
    if chats.is_empty() {
        println!("no chats in {space} yet");
    }
    let now = crate::state::now();
    for c in chats {
        println!(
            "{}  {:>8} ago  {}{}",
            &c.id[..8],
            ago(now.saturating_sub(c.modified)),
            sys::for_terminal(&c.title),
            if c.main {
                "  (the space's conversation)"
            } else if c.window {
                "  (running, started from the hub)"
            } else if c.running {
                "  (running)"
            } else {
                ""
            }
        );
    }
    Ok(())
}

fn ago(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

pub fn log(space: &str, n: usize) -> Result<()> {
    let v = crate::activity::list(space, n)?;
    if v.is_empty() {
        println!("no commands recorded for {space} yet");
        return Ok(());
    }
    // The chats wrote these: nothing in them may steer the terminal.
    let t = |s: &str| sys::for_terminal(s).into_owned();
    for e in v.iter().rev() {
        let when = ops::rfc3339(e.t);
        let chat = t(&e.chat);
        if !e.msg.is_empty() {
            println!(
                "{when}  {chat}  {} sent: {}",
                t(&e.by),
                t(&e.msg).replace('\n', "\n    ")
            );
        } else if !e.by.is_empty() {
            println!("{when}  {chat}  {}: {}", t(&e.by), t(&e.note));
        } else if e.note.is_empty() {
            println!("{when}  {chat}  {}", t(&e.cmd).replace('\n', "\n    "));
        } else {
            println!("{when}  {chat}  NOTE: {}", t(&e.note));
        }
    }
    Ok(())
}

pub fn chat_rm(space: &str, id: &str) -> Result<()> {
    let id = ops::chat_rm(space, id)?;
    println!("deleted chat {} from the hub", &id[..8]);
    Ok(())
}

pub fn share(space: &str, account: &str, level: &str) -> Result<()> {
    let level = match level {
        "none" => None,
        l => Some(l.parse()?),
    };
    println!("{}", ops::space_share(space, account, level)?);
    Ok(())
}

pub fn owner(space: &str, account: Option<&str>) -> Result<()> {
    println!("{}", ops::space_owner(space, account)?);
    Ok(())
}

pub fn chat_send(space: &str, id: &str, text: &str) -> Result<()> {
    let by = format!(
        "hub:{}",
        std::env::var("SUDO_USER").unwrap_or_else(|_| "root".into())
    );
    crate::chat::send(space, id, text, &by)?;
    println!("sent");
    Ok(())
}

pub fn chat_stop(space: &str, id: &str) -> Result<()> {
    let id = ops::chat_stop(space, id)?;
    println!("stopped chat {}", &id[..8]);
    Ok(())
}

pub fn chat_open(space: &str, id: Option<&str>, title: Option<&str>) -> Result<()> {
    let o = ops::chat_open(space, id, title, None)?;
    let what = if id.is_some() {
        "back to chat"
    } else {
        "new chat"
    };
    chat_opened(space, what, &o);
    Ok(())
}

fn chat_opened(space: &str, what: &str, o: &ops::ChatOpened) {
    if o.window {
        println!(
            "{space}: {what} {} in a window of its own; it shows in the Claude app \
             (or: sudo thorn attach {space}, then Ctrl-b n)",
            &o.id[..8]
        );
    } else if o.restarted {
        println!("{space}: {what} {} (restarted into it)", &o.id[..8]);
    } else {
        println!("{space}: {what} {}; it starts with the space", &o.id[..8]);
    }
}

/// A new chat, named and with a first message if given.
/// `agent`: with which of the space's Claudes (None: its first).
pub fn chat_new(
    space: &str,
    agent: Option<&str>,
    name: Option<&str>,
    message: Option<&str>,
) -> Result<()> {
    let o = ops::chat_open(space, None, name, agent)?;
    chat_opened(space, "new chat", &o);
    if let Some(m) = message.filter(|m| !m.trim().is_empty()) {
        crate::chat::send(space, &o.id, m, &by_cli()).with_context(|| {
            format!(
                "the chat started, but the message was not sent: sudo thorn chat send {space} {} TEXT",
                &o.id[..8]
            )
        })?;
        println!("sent the first message");
    }
    Ok(())
}

pub fn login_as(name: &str, host: Option<&str>, access: crate::state::Access) -> Result<()> {
    println!("{}", ops::space_login(name, host, access)?);
    Ok(())
}

pub fn connect(name: &str, host: &str, access: Option<crate::state::Access>) -> Result<()> {
    println!("{}", ops::space_connect(name, host, access)?);
    Ok(())
}

pub fn disconnect(name: &str, host: &str) -> Result<()> {
    println!("{}", ops::space_disconnect(name, host)?);
    Ok(())
}

/// thorn root SPACE [--host H] [--take] --for 8h | --forever | --ask | --off
pub fn root(
    name: &str,
    host: Option<&str>,
    take: bool,
    duration: Option<&str>,
    forever: bool,
    ask: bool,
    off: bool,
) -> Result<()> {
    let root = if off {
        None
    } else if ask {
        ops::parse_root("ask")?
    } else if forever {
        ops::parse_root("forever")?
    } else {
        match duration {
            Some(d) => ops::parse_root(d)?,
            None => ops::parse_root("8h")?,
        }
    };
    println!("{}", ops::space_root(name, host, root, take)?);
    Ok(())
}

pub fn remote(name: &str, on: bool) -> Result<()> {
    let restarted = ops::space_set_remote(name, on)?;
    let again = if restarted { " (restarted)" } else { "" };
    if on {
        println!("{name}: Remote Control on{again}");
    } else {
        println!("{name}: Remote Control off{again}; use it with: sudo thorn attach {name}");
    }
    Ok(())
}

/// thorn claude remote SPACE [on|off]
pub fn claude_remote(name: &str, state: Option<&str>) -> Result<()> {
    if let Some(st) = state {
        return remote(name, st == "on");
    }
    let o = ops::overview(false)?;
    let s = o
        .spaces
        .iter()
        .find(|s| s.name == name)
        .with_context(|| format!("no space named {name:?} (thorn ls lists them)"))?;
    if !s.has(crate::config::CLAUDE) {
        bail!("space {name} runs no Claude; Remote Control here is Claude's (for Codex: thorn codex remote {name})");
    }
    if s.remote_control {
        println!(
            "{name}: Remote Control on; the Claude app and claude.ai/code list it as {}",
            s.rc_name
        );
    } else {
        println!(
            "{name}: Remote Control off, only from the hub (sudo thorn claude remote {name} on)"
        );
    }
    Ok(())
}

/// thorn approvals [--all]
pub fn approvals(all: bool) -> Result<()> {
    sys::require_root()?;
    let asks: Vec<crate::asks::Ask> = crate::asks::list()
        .into_iter()
        .filter(|a| all || a.waiting())
        .take(if all { 30 } else { usize::MAX })
        .collect();
    if asks.is_empty() {
        println!(
            "{}",
            if all {
                "no asks yet"
            } else {
                "nothing waiting for approval"
            }
        );
        return Ok(());
    }
    for a in &asks {
        println!(
            "{}  {} on {}  {}  {}",
            a.id,
            a.space,
            a.host,
            ops::rfc3339(a.time),
            match (a.state.as_str(), a.rc) {
                ("done", Some(rc)) => format!("ran (exit {rc}), approved by {}", a.by),
                ("approved", _) => format!("approved by {}", a.by),
                ("denied", _) => format!("refused by {}", a.by),
                (s, _) => s.to_string(),
            }
        );
        println!("    as root, in {}: {}", a.cwd, a.cmd);
        if a.input_len > 0 {
            println!("    with {} bytes on its standard input:", a.input_len);
            for l in a.input.lines().take(40) {
                println!("    | {l}");
            }
        }
        for f in &a.flags {
            println!("    ! {f}");
        }
    }
    if !all {
        println!(
            "\napprove with: sudo thorn approve ID   refuse with: sudo thorn deny ID [--reason R]"
        );
    }
    Ok(())
}

/// thorn approve ID / thorn deny ID
pub fn decide(id: &str, approve: bool, reason: Option<&str>) -> Result<()> {
    sys::require_root()?;
    let by = format!(
        "hub:{}",
        std::env::var("SUDO_USER").unwrap_or_else(|_| "root".into())
    );
    let a = crate::asks::decide(id, approve, &by, reason.unwrap_or(""))?;
    println!(
        "{} {}: {} on {}",
        if approve { "approved" } else { "refused" },
        a.id,
        a.space,
        a.host
    );
    Ok(())
}

// ---------------------------------------------------------- Codex chats

fn by_cli() -> String {
    format!(
        "hub:{}",
        std::env::var("SUDO_USER").unwrap_or_else(|_| "root".into())
    )
}

/// A chat's whole id from its start.
fn codex_chat(at: At, chat: &str) -> Result<String> {
    // A whole Codex id is taken as it is (an archived chat is not listed).
    if chat.len() == 36 && uuid::Uuid::parse_str(chat).is_ok() {
        return Ok(chat.to_string());
    }
    let chat = chat.trim();
    let ids: Vec<String> = crate::bridge::chats(at, false)?
        .into_iter()
        .map(|c| c.id)
        .collect();
    if ids.iter().any(|id| id == chat) {
        return Ok(chat.to_string());
    }
    let lower = chat.to_ascii_lowercase();
    let found: Vec<String> = ids
        .into_iter()
        .filter(|id| !chat.is_empty() && (id.starts_with(chat) || id.starts_with(&lower)))
        .collect();
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => anyhow::bail!("no chat in {} starts with {chat}", at.space),
        _ => anyhow::bail!("more than one chat starts with {chat}: give more of its id"),
    }
}

/// thorn chat move
pub fn chat_move(at: At, chat: &str, bridged: bool, to: &str) -> Result<()> {
    sys::require_root()?;
    let id = if bridged {
        codex_chat(at, chat)?
    } else {
        chat.to_string()
    };
    let m = crate::migrate::chat_move(at, &id, bridged, to, &by_cli())?;
    print_moved(&m);
    Ok(())
}

/// thorn chat import SPACE FILE
pub fn chat_import(space: &str, file: &std::path::Path) -> Result<()> {
    sys::require_root()?;
    let meta = std::fs::metadata(file).with_context(|| format!("reading {}", file.display()))?;
    if meta.len() > crate::migrate::MAX_IMPORT as u64 {
        bail!("files up to {} MB", crate::migrate::MAX_IMPORT >> 20);
    }
    let data = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let m = crate::migrate::import(space, &name, &data, &by_cli())?;
    print_moved(&m);
    Ok(())
}

fn print_moved(m: &crate::migrate::Moved) {
    if m.carried {
        println!(
            "carried over into a new chat in {}: {} (it reads the old one)",
            m.space, m.id
        );
    } else {
        println!("in {} now: chat {}", m.space, m.id);
    }
    if !m.note.is_empty() {
        println!("{}", m.note);
    }
}

/// thorn chat export
pub fn chat_export(
    at: At,
    chat: &str,
    bridged: bool,
    format: &str,
    output: Option<&std::path::Path>,
) -> Result<()> {
    sys::require_root()?;
    let t = if bridged {
        crate::export::bridged(at, &codex_chat(at, chat)?)?
    } else {
        crate::export::claude(at.space, chat)?
    };
    let text = crate::export::render(&t, format)?;
    match output {
        Some(path) => {
            std::fs::write(path, &text).with_context(|| format!("writing {}", path.display()))?;
            println!(
                "wrote {} ({} messages{})",
                path.display(),
                t.messages.len(),
                if t.partial {
                    ", its start left out"
                } else {
                    ""
                }
            );
        }
        None => {
            use std::io::IsTerminal as _;
            if std::io::stdout().is_terminal() {
                print!("{}", sys::for_terminal(&text));
            } else {
                print!("{text}");
            }
        }
    }
    Ok(())
}

pub fn codex_chats(at: At, archived: bool) -> Result<()> {
    let chats = crate::bridge::chats(at, archived)?;
    if chats.is_empty() && archived {
        println!("no archived chats in {}", at.space);
    } else if chats.is_empty() {
        println!(
            "no chats in {0} yet: thorn chat new {0} --agent {1} --message TEXT",
            at.space,
            at.agent.unwrap_or(crate::config::CODEX)
        );
    }
    let now = crate::state::now();
    for c in chats {
        let state = crate::bridge::state_label(&c.state);
        println!(
            "{}  {:>8} ago  {}{}",
            c.id,
            ago(now.saturating_sub(c.updated)),
            sys::for_terminal(&c.title),
            if state.is_empty() {
                String::new()
            } else {
                format!("  ({state})")
            }
        );
    }
    Ok(())
}

pub fn codex_show(at: At, chat: &str, turns: u32) -> Result<()> {
    let id = codex_chat(at, chat)?;
    let f = crate::bridge::feed(at, &id, 0, turns)?;
    // Codex and the space wrote all of it: printed once it is safe for the
    // terminal.
    use std::fmt::Write as _;
    let mut out = String::new();
    macro_rules! p {
        ($($a:tt)*) => {{
            let _ = writeln!(out, $($a)*);
        }};
    }
    p!("# {}", f.title);
    if f.more {
        p!("(earlier turns left out: --turns N for more)");
    }
    for it in &f.items {
        match it.kind.as_str() {
            "user" => p!(
                "\n> {}{}{}",
                it.text.replace('\n', "\n> "),
                if it.files.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\n  (files: {})",
                        it.files
                            .iter()
                            .map(|f| crate::bridge::shown_name(f))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                },
                it.by
                    .as_ref()
                    .map(|b| format!("\n  (sent by {b})"))
                    .unwrap_or_default()
            ),
            "agent" | "plan" => p!("\n{}", it.text),
            "command" => {
                let exit = it.exit.map(|e| format!(" (exit {e})")).unwrap_or_default();
                p!("\n$ {}{exit}", it.text);
            }
            "files" => p!("\nchanged files:\n{}", it.text),
            "reasoning" => {}
            _ => p!("\n[{}] {}", it.kind, it.text),
        }
    }
    for a in &f.asks {
        p!(
            "\nasks ({}), number {}:\n{}\n{}",
            a.kind,
            a.key,
            a.text,
            a.detail
        );
        for q in &a.questions {
            let opts: Vec<&str> = q.options.iter().map(|(l, _)| l.as_str()).collect();
            p!("  {}: {} [{}]", q.id, q.question, opts.join(" / "));
        }
        p!(
            "answer: sudo thorn chat answer {1} {2} {3} accept|session|decline|cancel --agent {0}",
            f.agent,
            at.space,
            crate::bridge::short_id(&id),
            a.key
        );
    }
    for q in &f.queued {
        p!("\n(queued, number {}) {}", q.key, q.text);
    }
    let state = crate::bridge::state_label(&f.state);
    if !state.is_empty() {
        p!("\n({state})");
    }
    if !f.notice.is_empty() {
        p!("\n{}", f.notice);
    }
    print!("{}", sys::for_terminal(&out));
    Ok(())
}

/// The files saved for the space, and the model and effort, to send.
fn codex_with(
    at: At,
    files: &[std::path::PathBuf],
    model: Option<String>,
    effort: Option<String>,
) -> Result<crate::bridge::With> {
    let mut with = crate::bridge::With {
        model: model.unwrap_or_default(),
        effort: effort.unwrap_or_default(),
        ..Default::default()
    };
    for f in files {
        let data = std::fs::read(f).with_context(|| format!("reading {}", f.display()))?;
        let name = f
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let at = crate::bridge::upload(at, &name, &data, &by_cli())?;
        println!("added {at}");
        with.files.push(at);
    }
    Ok(with)
}

pub fn codex_new(
    at: At,
    text: &str,
    name: Option<&str>,
    files: &[std::path::PathBuf],
    model: Option<String>,
    effort: Option<String>,
) -> Result<()> {
    let with = codex_with(at, files, model, effort)?;
    let id = crate::bridge::new(at, text, &with, name.unwrap_or(""), &by_cli())?;
    println!("started chat {id}");
    Ok(())
}

pub fn codex_send(
    at: At,
    chat: &str,
    text: &str,
    files: &[std::path::PathBuf],
    model: Option<String>,
    effort: Option<String>,
) -> Result<()> {
    let id = codex_chat(at, chat)?;
    let with = codex_with(at, files, model, effort)?;
    let queued = crate::bridge::send(at, &id, text, &with, &by_cli())?;
    println!(
        "{}",
        if queued {
            "queued: it goes once the turn under way ends"
        } else {
            "sent"
        }
    );
    Ok(())
}

pub fn codex_models(at: At) -> Result<()> {
    let list = crate::bridge::models(at)?;
    if list.is_empty() {
        println!(
            "{} offers no list of models here",
            crate::config::agent_title(at.agent.unwrap_or(crate::config::CODEX))
        );
    }
    for m in list {
        println!(
            "{}{}  {}  efforts: {}{}",
            m.id,
            if m.default { " (default)" } else { "" },
            m.name,
            m.efforts.join(", "),
            if m.images { "" } else { "  (no pictures)" }
        );
    }
    Ok(())
}

/// Sends the messages held in a chat's queue on.
pub fn codex_resume(at: At, chat: &str) -> Result<()> {
    let id = codex_chat(at, chat)?;
    crate::bridge::resume(at, &id, &by_cli())?;
    println!("sent on");
    Ok(())
}

pub fn codex_unqueue(at: At, chat: &str, key: u64) -> Result<()> {
    let id = codex_chat(at, chat)?;
    crate::bridge::unqueue(at, &id, key, &by_cli())?;
    println!("taken back");
    Ok(())
}

pub fn codex_stop(at: At, chat: &str) -> Result<()> {
    let id = codex_chat(at, chat)?;
    crate::bridge::stop(at, &id, &by_cli())?;
    println!("stopped");
    Ok(())
}

pub fn codex_answer(
    at: At,
    chat: &str,
    ask: u64,
    decision: &str,
    answers: &[String],
) -> Result<()> {
    let id = codex_chat(at, chat)?;
    let mut map = std::collections::BTreeMap::new();
    for a in answers {
        let Some((k, v)) = a.split_once('=') else {
            anyhow::bail!("--answer takes ID=ANSWER");
        };
        map.insert(k.to_string(), v.to_string());
    }
    crate::bridge::answer(at, &id, ask, decision, &map, &by_cli())?;
    println!("answered");
    Ok(())
}

pub fn codex_rename(at: At, chat: &str, name: &str) -> Result<()> {
    let id = codex_chat(at, chat)?;
    crate::bridge::rename(at, &id, name)?;
    println!("renamed");
    Ok(())
}

/// Who acted, for the space's log: the admin behind sudo.
fn hub_by() -> String {
    format!(
        "hub:{}",
        std::env::var("SUDO_USER").unwrap_or_else(|_| "root".into())
    )
}

/// What each setting of `thorn antigravity allow` does, in a line.
fn auto_allow_text(a: crate::state::AutoAllow) -> &'static str {
    match a {
        crate::state::AutoAllow::Ask => "each permission request waits for an answer on the hub",
        crate::state::AutoAllow::Ssh => {
            "commands that are only ssh and scp to its machines are allowed by themselves; \
             the rest waits for an answer on the hub"
        }
        crate::state::AutoAllow::All => {
            "every permission request is allowed by itself: the access each machine gives \
             the space is the only limit"
        }
    }
}

/// thorn antigravity allow SPACE [ask|ssh|all]
pub fn auto_allow(space: &str, level: Option<&str>) -> Result<()> {
    match level {
        Some(l) => {
            let allow = crate::state::AutoAllow::parse(l).context("ask, ssh or all")?;
            let agent = ops::space_set_auto_allow(space, None, allow, &hub_by())?;
            println!(
                "{space}: {} {}",
                crate::config::agent_title(&agent),
                auto_allow_text(allow)
            );
        }
        None => {
            let (cfg, state) = ctx::read_only()?;
            let s = state.space(space)?;
            let Some(r) = s.agents.iter().find(|r| cfg.acp(&r.agent)) else {
                bail!("space {space} has no agent behind the hub's ACP bridge (Antigravity)");
            };
            println!(
                "{space}: {} ({}): {}",
                crate::config::agent_title(&r.agent),
                r.auto_allow.word(),
                auto_allow_text(r.auto_allow)
            );
        }
    }
    Ok(())
}

/// thorn antigravity remote SPACE [on|off] [--name NAME]
pub fn antigravity_remote(space: &str, state: Option<&str>, name: Option<&str>) -> Result<()> {
    let by = hub_by();
    if let Some(n) = name {
        let shown = ops::space_set_antigravity_name(space, n, &by)?;
        println!("{space}: the Antigravity app lists it as {shown}");
    }
    if let Some(s) = state {
        ops::space_set_antigravity_remote(space, s == "on", &by)?;
    }
    let (_, st) = ctx::read_only()?;
    let s = st.space(space)?;
    let Some(r) = s.run(crate::config::ANTIGRAVITY) else {
        bail!("space {space} runs no Antigravity");
    };
    let shown = r.remote.name.as_deref().unwrap_or(&s.rc_name);
    if r.remote.on {
        println!("{space}: Remote Control on; the Antigravity app lists it as {shown}");
    } else {
        println!(
            "{space}: Remote Control off (it would be {shown}; sudo thorn antigravity remote {space} on)"
        );
    }
    Ok(())
}

/// thorn codex remote SPACE [on|off]
pub fn codex_remote(space: &str, state: Option<&str>) -> Result<()> {
    let by = hub_by();
    match state {
        Some(s) => {
            let on = s == "on";
            let restarted = ops::space_set_codex_remote(space, on, &by)?;
            println!(
                "{space}: Remote Control {}{}",
                if on { "on" } else { "off" },
                if restarted { " (restarted)" } else { "" }
            );
            if on {
                println!("Pair a device with: sudo thorn codex pair {space}");
            }
        }
        None => {
            let r = crate::codex::remote(At::new(space, Some(crate::config::CODEX)))?;
            if !r.on {
                println!("{space}: Remote Control off (sudo thorn codex remote {space} on)");
            } else {
                println!(
                    "{space}: Remote Control {}; the Codex app lists it as {}",
                    r.status,
                    if r.name.is_empty() {
                        "?"
                    } else {
                        r.name.as_str()
                    }
                );
            }
        }
    }
    Ok(())
}

/// thorn codex pair SPACE
pub fn codex_pair(space: &str) -> Result<()> {
    let p = crate::codex::pair(At::new(space, Some(crate::config::CODEX)), &hub_by())?;
    let left = p.expires - i64::try_from(crate::state::now()).unwrap_or(0);
    println!("Pairing code: {}", p.code);
    println!(
        "In the Codex app: Settings > Connections, add a device, and enter it{}.",
        if left > 0 {
            format!(" within {} minutes", (left + 59) / 60)
        } else {
            String::new()
        }
    );
    Ok(())
}

/// thorn codex devices SPACE
pub fn codex_devices(space: &str) -> Result<()> {
    let list = crate::codex::devices(At::new(space, Some(crate::config::CODEX)))?;
    if list.is_empty() {
        println!("no devices paired with {space}");
    }
    let now = crate::state::now();
    for d in list {
        println!(
            "{}  {}{}  {}",
            d.id,
            crate::sys::for_terminal(&d.name),
            if d.what.is_empty() {
                String::new()
            } else {
                format!(" ({})", crate::sys::for_terminal(&d.what))
            },
            if d.seen == 0 {
                "never seen".to_string()
            } else {
                format!("seen {}", ago(now.saturating_sub(d.seen)))
            }
        );
    }
    Ok(())
}

/// thorn codex unpair SPACE DEVICE
pub fn codex_unpair(space: &str, device: &str) -> Result<()> {
    crate::codex::unpair(
        At::new(space, Some(crate::config::CODEX)),
        device,
        &hub_by(),
    )?;
    println!("removed {device}: it can no longer reach {space}");
    Ok(())
}

pub fn codex_delete(at: At, chat: &str) -> Result<()> {
    let id = codex_chat(at, chat)?;
    crate::bridge::delete(at, &id, &hub_by())?;
    println!("deleted chat {}", crate::bridge::short_id(&id));
    Ok(())
}

pub fn codex_archive(at: At, chat: &str) -> Result<()> {
    let id = codex_chat(at, chat)?;
    crate::bridge::archive(at, &id)?;
    println!("archived chat {}", crate::bridge::short_id(&id));
    Ok(())
}

/// thorn codex unarchive: the chat by its whole id, or the start of it
/// among the archived ones.
pub fn codex_unarchive(at: At, chat: &str) -> Result<()> {
    let chat = chat.trim();
    let found: Vec<String> = crate::bridge::chats(at, true)?
        .into_iter()
        .map(|c| c.id)
        .filter(|id| !chat.is_empty() && id.starts_with(chat))
        .collect();
    let id = match found.as_slice() {
        [one] => one.clone(),
        [] => anyhow::bail!("no archived chat in {} starts with {chat}", at.space),
        _ => anyhow::bail!("more than one archived chat starts with {chat}: give more of its id"),
    };
    crate::bridge::unarchive(at, &id)?;
    println!("brought back chat {}", crate::bridge::short_id(&id));
    Ok(())
}
