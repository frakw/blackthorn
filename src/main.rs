//! thorn: the command-line interface of blackthorn.

mod acp_bridge;
mod activity;
mod agents;
mod api;
mod apply;
mod asks;
mod backup;
mod bridge;
mod ca;
mod chat;
mod clock;
mod codex;
mod codex_bridge;
mod config;
mod config_cmd;
mod ctx;
mod doctor;
mod export;
mod firewall;
mod harden;
mod highlight;
mod host_cmd;
mod http;
mod i18n;
mod init_cmd;
mod keys;
mod logins;
mod map;
mod markdown;
mod migrate;
mod notify;
mod ops;
mod paths;
mod reach;
mod remote;
mod render;
mod runner;
mod seal;
mod secrets;
mod space_cmd;
mod state;
mod sys;
mod tls;
mod units;
mod view_cmd;
mod web;
mod web_cmd;
mod webauth;
mod webauthn;

use anyhow::Result;
use clap::{Parser, Subcommand};
use ops::Action;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "thorn",
    version,
    about = "blackthorn: an isolated hub where AI agents work on your machines over SSH, one way only.",
    after_help = "Most commands change system state and must run as root (sudo thorn ...).\n\
                  Everything here is also in the web UI (thorn web), and the other way round."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Set up this machine: directories, systemd units, firewall.
    Init {
        /// Copy this Claude Code binary to where spaces run it from
        /// (e.g. ~/.local/bin/claude). `thorn agent install claude` downloads
        /// and installs it instead.
        #[arg(long, value_name = "PATH")]
        claude_from: Option<PathBuf>,
        /// On a first install, leave the web UI off (turn it on later with
        /// `thorn web enable`).
        #[arg(long)]
        no_web: bool,
    },
    /// Check what the hub needs to work, one thing at a time, each
    /// finding with what to do about it.
    Doctor {
        /// Add what someone helping you needs to see: the system, the
        /// units' states and the last lines of the hub's own log, with
        /// e-mail addresses and long keys cut short. Read it before you
        /// pass it on.
        #[arg(long)]
        report: bool,
    },
    /// The hub at a glance: machines and the spaces on them.
    Status {
        /// Machine-readable.
        #[arg(long)]
        json: bool,
    },
    /// List spaces.
    Ls,
    /// Create a space: what AI agents may do on a machine (more machines
    /// later: thorn connect). Each agent runs as a user of its own here.
    New {
        /// The machine it works on.
        host: String,
        /// claude (default), codex, antigravity, opencode, grok, or an
        /// agent from config.toml; several with --agent claude --agent
        /// codex (or claude,codex).
        #[arg(long = "agent")]
        agents: Vec<String>,
        /// Default: <host>-<agent>.
        #[arg(long)]
        name: Option<String>,
        /// Claude: one conversation you can also type into on the terminal,
        /// instead of a Remote Control server with many chats.
        #[arg(long)]
        single: bool,
        /// Claude: without Remote Control; use it only from the hub's
        /// terminal (thorn attach, or the web UI).
        #[arg(long)]
        local: bool,
        /// The name the Claude app lists its Remote Control environment by
        /// (default: <machine>-<space>, or the space name if it starts
        /// with the machine's). It is also the work folder's name.
        #[arg(long)]
        rc_name: Option<String>,
        /// Extra argument for the agent, e.g. --arg=--permission-mode --arg=acceptEdits.
        #[arg(long = "arg", allow_hyphen_values = true)]
        args: Vec<String>,
        /// Its usual login on its machine: read-only or user. Default:
        /// user where the machine has one, else read-only.
        #[arg(long, value_parser = ["read-only", "readonly", "user"])]
        access: Option<String>,
        /// Root from the start, for a time (8h; at most 72h) or "forever";
        /// "no" for none. Default: 8h on a machine set up for logins of
        /// each space's own (thorn host setup).
        #[arg(long)]
        root: Option<String>,
    },
    /// Sign a space's agent in, then start it. Codex: a device code (a
    /// page and a code to enter there). OpenCode, Grok and other ACP
    /// agents: their own sign-in command, at this terminal. Or --api-key.
    Login {
        name: String,
        /// Which agent, in a space of several.
        #[arg(long)]
        agent: Option<String>,
        /// Read an API key from standard input instead (Codex,
        /// Antigravity, Grok, and ACP agents with `key_env`).
        #[arg(long)]
        api_key: bool,
    },
    /// A space's agents: list them, add one, take one away.
    #[command(subcommand)]
    Agent(AgentCmd),
    /// Delete a space (its files are archived unless --purge). Its logins
    /// on its machine go too; its folder there (/srv/<name>) stays unless
    /// --purge-data.
    Rm {
        name: String,
        #[arg(long)]
        purge: bool,
        #[arg(long)]
        purge_data: bool,
    },
    /// Rename a space (and its Remote Control name, if it was the default).
    /// `thorn rename SPACE SPACE --rc-name NAME` changes only the name the
    /// Claude app lists it by; the space restarts, its chats stay.
    Rename {
        old: String,
        new: String,
        #[arg(long)]
        rc_name: Option<String>,
    },
    /// Start spaces (each of their agents, or --agent).
    Start {
        names: Vec<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Stop spaces.
    Stop {
        names: Vec<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Restart spaces (to pick up new instructions or a new Claude Code).
    Restart {
        names: Vec<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Open a space's terminal (its first agent's, or --agent's). Leave
    /// with Ctrl-b then d.
    Attach {
        name: String,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Print what a space's terminal shows.
    Screen {
        name: String,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Type into a space's terminal (a line, followed by Enter), or press a key.
    Send {
        name: String,
        #[arg(long)]
        agent: Option<String>,
        text: Option<String>,
        /// Enter, Escape, C-c, Up, Down, Tab or BSpace.
        #[arg(long)]
        key: Option<String>,
        /// Type the text without pressing Enter.
        #[arg(long)]
        no_enter: bool,
    },
    /// What spaces with root on approval asked to run as root (waiting
    /// ones; --all: the latest decided too).
    Approvals {
        #[arg(long)]
        all: bool,
    },
    /// Approve an ask: the command runs as root on the machine, as asked.
    Approve { id: String },
    /// Refuse an ask.
    Deny {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Watch the machines for asks (run by blackthorn-asks.service).
    #[command(name = "_asks", hide = true)]
    AsksWatch,
    /// Set a space's usual login on one of its machines: read-only or
    /// user. It applies at once; the space and its chats go on.
    Access {
        name: String,
        #[arg(value_parser = ["read-only", "readonly", "user"])]
        access: String,
        /// Which of its machines (needed when it has more than one).
        #[arg(long)]
        host: Option<String>,
    },
    /// Give a space root on one of its machines, for a time (default 8h, at
    /// most 72h) or until taken back; or take it back. When it ends, the
    /// space goes back to its usual login there; its chats go on. One space
    /// at a time has root on a machine.
    Root {
        name: String,
        /// Which of its machines (needed when it has more than one).
        #[arg(long)]
        host: Option<String>,
        /// Take root over from the space that has it there.
        #[arg(long, conflicts_with = "off")]
        take: bool,
        #[arg(long = "for", value_name = "DURATION", conflicts_with_all = ["forever", "ask", "off"])]
        duration: Option<String>,
        #[arg(long, conflicts_with_all = ["ask", "off"])]
        forever: bool,
        /// Root on approval: it logs in as its user, and each command it
        /// wants as root waits until you approve it (thorn approvals).
        #[arg(long, conflicts_with = "off")]
        ask: bool,
        #[arg(long)]
        off: bool,
    },
    /// The commands a space ran, oldest first (copied from its chats every
    /// minute into /var/log/blackthorn).
    Log {
        name: String,
        /// How many of the latest.
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
    },
    /// Turn a Claude space's Remote Control on or off (the same as thorn
    /// claude remote). Off, it is one local conversation, reached only from
    /// the hub (thorn attach, the web UI).
    Remote {
        name: String,
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Share a space with another web account: view (read its chats and
    /// terminal), use (also type into chats, start and stop), manage (also
    /// change and delete it), or none (stop sharing). Hub admins see every
    /// space anyway.
    Share {
        name: String,
        account: String,
        #[arg(value_parser = ["view", "use", "manage", "none"])]
        level: String,
    },
    /// Give a space to another web account (the old owner may still manage
    /// it). "--hub" gives it to the hub admins only.
    Owner {
        name: String,
        #[arg(required_unless_present = "hub")]
        account: Option<String>,
        #[arg(long)]
        hub: bool,
    },
    /// A space's chats, whichever agent's: list, show, start, send to,
    /// stop, answer, rename, archive, delete, export, move.
    Chat {
        /// Which of the space's agents (default: Claude where the space
        /// runs it, else its only agent with chats on the hub).
        #[arg(long, global = true)]
        agent: Option<String>,
        #[command(subcommand)]
        cmd: ChatCmd,
    },
    /// Let a space work on one more machine (default: read-only there).
    Connect {
        name: String,
        host: String,
        #[arg(long, value_parser = ["read-only", "readonly", "user"])]
        access: Option<String>,
    },
    /// Take a machine from a space: its root and logins there go; its
    /// /srv folder there stays.
    Disconnect { name: String, host: String },
    /// Save everything blackthorn keeps (settings, machine keys, accounts,
    /// spaces with their Claude logins and chats, logs) to one file. It
    /// holds every secret on the hub: give it a password, or keep it like
    /// one. On a terminal it asks whether to.
    Export {
        /// Where to write it.
        file: std::path::PathBuf,
        /// Protect it with a password (asked for; without a terminal, read
        /// from the first line of standard input).
        #[arg(long, conflicts_with = "no_password")]
        password: bool,
        /// No password, without asking.
        #[arg(long)]
        no_password: bool,
    },
    /// Bring back an export made by this version of blackthorn or an
    /// older one, on this hub or a new one (after `thorn init`). What is
    /// here is set aside.
    Import {
        file: std::path::PathBuf,
        /// Replace the spaces and machines this hub has now.
        #[arg(long)]
        replace: bool,
    },
    /// Install the latest blackthorn release (settings, accounts and spaces
    /// stay).
    Update {
        /// Only say whether there is a newer release.
        #[arg(long)]
        check: bool,
        /// Go back to the version the last update replaced, with the
        /// spaces, machines and settings as they were then (says what
        /// that means; --yes does it).
        #[arg(long, conflicts_with = "check")]
        rollback: bool,
        #[arg(long, requires = "rollback")]
        yes: bool,
    },
    /// Push notifications (ntfy): a machine trying to connect back, a space
    /// failing or needing login, blocks and root time ending, new releases.
    #[command(subcommand)]
    Notify(NotifyCmd),
    /// Tailscale on the hub: install it, sign in, its web interface.
    #[command(subcommand)]
    Tailscale(TailscaleCmd),
    /// Claude Code on the hub, for Claude spaces: install or update it.
    #[command(subcommand)]
    Claude(ClaudeCmd),
    /// OpenAI's Codex on the hub, for Codex spaces, and their chats.
    #[command(subcommand)]
    Codex(CodexCmd),
    /// Google's Antigravity CLI on the hub, for Antigravity spaces, and
    /// their chats.
    #[command(subcommand, alias = "agy")]
    Antigravity(AntigravityCmd),
    /// SSH certificates: what machines trust, the recovery key, a new CA.
    #[command(subcommand)]
    Ca(CaCmd),
    /// Secrets a space's programs use (API keys, passwords), put on its
    /// machines as files; never shown again, never in a chat.
    #[command(subcommand)]
    Secret(SecretCmd),
    /// Show or change the settings the web UI can change too.
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Manage the machines spaces work on.
    #[command(subcommand)]
    Host(HostCmd),
    /// The web UI and its accounts.
    #[command(subcommand)]
    Web(WebCmd),
    /// Two-factor SSH logins to this hub.
    #[command(subcommand)]
    Harden(HardenCmd),
    /// Show or reload the firewall.
    #[command(subcommand)]
    Firewall(FirewallCmd),
    /// Rewrite every generated file and reload the firewall.
    Apply,

    #[command(name = "_run", hide = true)]
    Run { key: String },
    #[command(name = "_codex", hide = true)]
    CodexBridge { key: String },
    #[command(name = "_acp", hide = true)]
    AcpBridge { key: String },
    #[command(name = "_load-keys", hide = true)]
    LoadKeys { key: String },
    #[command(name = "_tick", hide = true)]
    Tick,
    /// For an installer: what the ACP registry (on standard input) says
    /// of an agent for a platform: its version, address and SHA-256.
    #[command(name = "_registry", hide = true)]
    Registry { agent: String, platform: String },
    /// Run by an update when the installer has ended: goes back to the
    /// version before if the hub does not answer.
    #[command(name = "_updated", hide = true)]
    Updated {
        /// The installer ended in an error.
        #[arg(long)]
        failed: bool,
        /// The version the update started from, e.g. 0.36.0.
        #[arg(long)]
        from: String,
    },
    #[command(name = "_certs", hide = true)]
    Certs,
    #[command(name = "_api", hide = true)]
    Api,
    #[command(name = "_web", hide = true)]
    WebServe,
    #[command(name = "_totp", hide = true)]
    Totp { secret: String },
}

fn secret_ls(space: Option<&str>) -> anyhow::Result<()> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    if let Some(s) = space {
        state.space(s)?;
    }
    let list = secrets::list(&state, space, state::now());
    if list.is_empty() {
        println!("no secrets yet: thorn secret set SPACE NAME");
    }
    for v in list {
        println!(
            "{} {}  {}  on {}  set {}{}{}{}",
            v.space,
            v.meta.name,
            v.path,
            v.meta.hosts.join(", "),
            humantime::format_rfc3339_seconds(
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(v.meta.set_at)
            ),
            if v.waiting.is_empty() {
                String::new()
            } else {
                format!("  (not yet on {})", v.waiting.join(", "))
            },
            if v.due { "  (time to replace it)" } else { "" },
            v.meta
                .leaked
                .as_ref()
                .map(|l| format!("  SEEN in {}: replace it", l.place))
                .unwrap_or_default()
        );
    }
    Ok(())
}

fn ca_status() -> anyhow::Result<()> {
    let st = ca::status()?;
    println!("hub CA:       {}", st.hub);
    println!(
        "recovery key: {}",
        st.recovery
            .as_deref()
            .unwrap_or("none yet (thorn ca recovery)")
    );
    println!(
        "trusted by:   {}",
        if st.trusting.is_empty() {
            "no machine yet".to_string()
        } else {
            st.trusting.join(", ")
        }
    );
    for (n, why) in &st.not {
        println!("not on {n}: {why}");
    }
    if !st.latest.is_empty() {
        println!("\nlatest certificates:");
        for l in &st.latest {
            println!("  {l}");
        }
    }
    Ok(())
}

fn ca_report(ok: &[String], failed: &[(String, String)]) {
    for n in ok {
        println!("{n}: done");
    }
    for (n, e) in failed {
        println!("{n}: not reached: {e}");
    }
    if !failed.is_empty() {
        println!("Run thorn ca push --recovery-key FILE once they can be reached.");
    }
}

#[derive(Subcommand)]
enum AgentCmd {
    /// A space's agents and how each stands.
    Ls { space: String },
    /// Give an agent of a space a name of its own, to tell it from the
    /// others: "thorn agent rename fig-claude claude work" makes it
    /// claude.work. Without NAME, it goes back to its kind's name alone.
    /// Its sign-in and chats stay; its chats' addresses change with it.
    Rename {
        space: String,
        /// As thorn agent ls shows it: claude, claude.work.
        agent: String,
        name: Option<String>,
    },
    /// A space's mailboxes: its agents leave each other letters, which the
    /// hub delivers (on or off; off unless turned on). Without on or off:
    /// the space's letters, the newest first.
    Mail {
        space: String,
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Whether a space's agents may read each other's chats (off unless
    /// turned on): on, the hub keeps each agent a read-only copy of the
    /// others' chats, with the space's secrets masked.
    ShareChats {
        space: String,
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Add an agent to a space: claude, codex, or one from config.toml.
    /// It runs as a user of its own here, and works on the space's
    /// machines as the space does.
    ///
    /// A space may have several of a kind, each signed in to an account of
    /// its own: add the kind again, and say what to call this one with
    /// --as (claude --as work: "claude.work"; without it they are numbered,
    /// "claude.2"). Other commands take that name: --agent claude.work.
    Add {
        space: String,
        agent: String,
        /// What to call it among the space's others of the kind.
        #[arg(long = "as", value_name = "NAME")]
        account: Option<String>,
    },
    /// Take an agent from a space (its sign-in and chats are archived,
    /// or deleted with --purge).
    Rm {
        space: String,
        agent: String,
        #[arg(long)]
        purge: bool,
    },
    /// The agents' programs on the hub (claude, codex, antigravity,
    /// opencode, grok), or the one named: its version, and whether an
    /// install is running.
    Status { agent: Option<String> },
    /// Install or update an agent's program on the hub with its maker's
    /// installer: claude (to /usr/local/bin/claude), codex (into
    /// /opt/codex), antigravity (the newest build Google lists, checked
    /// against its SHA-512, into /opt/antigravity), opencode (the build
    /// the ACP registry lists, checked against its SHA-256, into
    /// /opt/opencode), grok (xAI's installer, to /usr/local/bin/grok).
    /// Spaces use the new version once restarted; new Claude chats at
    /// once.
    #[command(alias = "update")]
    Install { agent: String },
}

#[derive(Subcommand)]
enum ChatCmd {
    /// List a space's chats, newest first. ID below may be the start of
    /// a chat's id.
    Ls {
        space: String,
        /// The archived chats instead (Codex, Antigravity, ACP agents).
        #[arg(long)]
        archived: bool,
    },
    /// Print a chat: its messages, commands and what the agent waits on.
    Show {
        space: String,
        id: String,
        /// How many of its latest turns (Codex, Antigravity, ACP agents;
        /// Claude's is printed whole).
        #[arg(long, default_value_t = 20)]
        turns: u32,
    },
    /// Delete a chat for good (Claude's: its transcript on the hub, and
    /// one started from the hub is stopped first; Codex's: in the Codex
    /// app too).
    Rm { space: String, id: String },
    /// Stop what the agent is doing in a chat (Claude: a chat started
    /// from the hub in a Remote Control space is closed).
    Stop { space: String, id: String },
    /// Send a message to a chat (as the chat page does). Claude: one the
    /// hub runs, and not while it asks a question. While another agent
    /// works: more for what it is doing (Codex), or queued until that
    /// ends (the others).
    Send {
        space: String,
        id: String,
        text: String,
        #[command(flatten)]
        with: CodexWith,
    },
    /// Send on the messages queued in a chat, held after a stop or an
    /// error (not Claude's).
    Resume { space: String, id: String },
    /// Take a queued message back (see `show` for its number; not
    /// Claude's).
    Unqueue {
        space: String,
        id: String,
        message: u64,
    },
    /// Answer what the agent asks (see `show` for its number): accept,
    /// session (and the same again in this chat), decline, or cancel (and
    /// stop). Not Claude's: answer those on the chat's page.
    Answer {
        space: String,
        id: String,
        ask: u64,
        decision: String,
        /// For questions: ID=ANSWER, repeated.
        #[arg(long = "answer")]
        answers: Vec<String>,
    },
    /// Name a chat (not Claude's).
    Rename {
        space: String,
        id: String,
        name: String,
    },
    /// Archive a chat: kept, out of the list (not Claude's).
    Archive { space: String, id: String },
    /// Bring an archived chat back into the list (see ls --archived).
    Unarchive { space: String, id: String },
    /// Start a new chat. A one-conversation space (single mode, Remote
    /// Control off) restarts into it; a Remote Control space runs it in a
    /// window of its own, shown in the Claude app.
    New {
        space: String,
        /// Its name (default: Claude names it). Claude Code gets the id's
        /// start and the name: `9cf982e0 NAME`.
        #[arg(long)]
        name: Option<String>,
        /// Its first message. Claude: typed in once it is ready (a chat
        /// in a window of its own, on a Remote Control space). Any other
        /// agent's chat starts with one.
        #[arg(long)]
        message: Option<String>,
        #[command(flatten)]
        with: CodexWith,
    },
    /// Go back to an earlier chat, the same way.
    Open { space: String, id: String },
    /// Export a chat to one file (or print it): md (Markdown), html, json
    /// (all of it), openai (the messages, in OpenAI's chat format).
    Export {
        space: String,
        id: String,
        #[command(flatten)]
        to: ExportTo,
    },
    /// Move a chat to another space. To a space with Claude it moves whole
    /// (and leaves this one); else it is carried over: a new chat there
    /// gets all of it as a file and goes on from it.
    Move {
        space: String,
        id: String,
        to: String,
    },
    /// Import a chat from a file into a space (any agent): a Claude Code
    /// transcript (~/.claude/projects/.../ID.jsonl), a Codex session
    /// (~/.codex/sessions/.../rollout-....jsonl), or a chat a hub exported
    /// (json, openai). A Claude transcript comes into Claude whole; anything
    /// else starts a new chat that reads it.
    Import {
        space: String,
        file: std::path::PathBuf,
    },
}

/// Where an exported chat goes, and as what.
#[derive(clap::Args)]
struct ExportTo {
    #[arg(long, short = 'f', default_value = "md", value_parser = ["md", "html", "json", "openai"])]
    format: String,
    /// The file to write (default: print it).
    #[arg(long, short = 'o')]
    output: Option<std::path::PathBuf>,
}

#[derive(Subcommand)]
enum ClaudeCmd {
    /// Its version, and whether an install is running.
    #[command(hide = true)]
    Status,
    /// Install or update it with Anthropic's installer (to
    /// /usr/local/bin/claude). New Claude sessions use the new version.
    #[command(hide = true)]
    Install,
    /// Remote Control: the space's Claude in the Claude app and on
    /// claude.ai/code, through Anthropic. Off, it is one local conversation,
    /// reached only from the hub. With no on or off: how it stands.
    Remote {
        space: String,
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
}

#[derive(Subcommand)]
enum CodexCmd {
    /// Its version, and whether an install is running.
    #[command(hide = true)]
    Status,
    /// Install or update it with OpenAI's installer (into /opt/codex).
    /// Codex spaces use the new version once restarted.
    #[command(hide = true)]
    Install,
    #[command(flatten)]
    Chat(BridgeChatCmd),
    /// The models Codex offers in a space, and their efforts.
    Models { space: String },
    /// Remote Control: the space's Codex in the Codex app on your phone or
    /// computer (Settings > Connections), through OpenAI's relay. With no
    /// on or off: how it stands.
    Remote {
        space: String,
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// A short-lived code to pair a device: in the Codex app, Settings >
    /// Connections, add a device.
    Pair { space: String },
    /// The devices paired with the space.
    Devices { space: String },
    /// Remove a paired device (its id, from `devices`).
    Unpair { space: String, device: String },
}

#[derive(Subcommand)]
enum AntigravityCmd {
    /// Its version, and whether an install is running.
    #[command(hide = true)]
    Status,
    /// Install or update it: the newest build Google lists, checked
    /// against its SHA-512, into /opt/antigravity. Antigravity spaces use
    /// the new version once restarted.
    #[command(hide = true)]
    Install,
    /// Which of its permission requests the hub allows by itself: ask
    /// (none; each waits for an answer on the hub), ssh (commands that
    /// are only ssh and scp to the space's machines, with plain options
    /// and local files in /tmp alone), or all. With none given: how it
    /// stands.
    Allow {
        space: String,
        #[arg(value_parser = ["ask", "ssh", "all"])]
        level: Option<String>,
    },
    /// Remote Control: the space in the Antigravity app
    /// (antigravity.google.com), through Google, with chats of the app's
    /// own (apart from the hub's). With neither on, off nor --name: how it
    /// stands.
    Remote {
        space: String,
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
        /// The name the app lists it under ("" for its Remote Control
        /// name).
        #[arg(long)]
        name: Option<String>,
    },
    /// List the models the agent offers, and their thinking levels.
    Models { space: String },
    #[command(flatten)]
    Chat(BridgeChatCmd),
}

/// The chats of a space whose agent works behind the hub's bridge (Codex,
/// Antigravity, an ACP agent): the same under `thorn codex` and `thorn
/// antigravity`.
#[derive(Subcommand)]
enum BridgeChatCmd {
    /// List a space's chats, latest first. CHAT below may be the start of
    /// a chat's id.
    #[command(hide = true)]
    Chats {
        space: String,
        /// The archived chats instead.
        #[arg(long)]
        archived: bool,
    },
    /// Print a chat: its messages, commands and what the agent waits on.
    #[command(hide = true)]
    Show {
        space: String,
        chat: String,
        /// How many of its latest turns.
        #[arg(long, default_value_t = 20)]
        turns: u32,
    },
    /// Start a chat with its first message.
    #[command(hide = true)]
    New {
        space: String,
        text: String,
        /// Its name (default: the agent names it).
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        with: CodexWith,
    },
    /// Send a message to a chat. While the agent works: more for what it is
    /// doing (Codex), or queued until that ends (the others).
    #[command(hide = true)]
    Send {
        space: String,
        chat: String,
        text: String,
        #[command(flatten)]
        with: CodexWith,
    },
    /// Stop what the agent is doing in a chat.
    #[command(hide = true)]
    Stop { space: String, chat: String },
    /// Send on the messages queued in a chat, held after a stop or an
    /// error.
    #[command(hide = true)]
    Resume { space: String, chat: String },
    /// Take a queued message back (see `show` for its number).
    #[command(hide = true)]
    Unqueue {
        space: String,
        chat: String,
        message: u64,
    },
    /// Answer what the agent asks (see `show` for its number): accept,
    /// session (and the same again in this chat), decline, or cancel (and
    /// stop).
    #[command(hide = true)]
    Answer {
        space: String,
        chat: String,
        ask: u64,
        decision: String,
        /// For questions: ID=ANSWER, repeated.
        #[arg(long = "answer")]
        answers: Vec<String>,
    },
    /// Name a chat.
    #[command(hide = true)]
    Rename {
        space: String,
        chat: String,
        name: String,
    },
    /// Archive a chat: kept, out of the list.
    #[command(hide = true)]
    Archive { space: String, chat: String },
    /// Bring an archived chat back into the list (see chats --archived).
    #[command(hide = true)]
    Unarchive { space: String, chat: String },
    /// Delete a chat for good (Codex: in the Codex app too).
    #[command(hide = true)]
    Rm { space: String, chat: String },
    /// Export a chat to one file (or print it): md (Markdown), html, json
    /// (all of it), openai (the messages, in OpenAI's chat format).
    #[command(hide = true)]
    Export {
        space: String,
        chat: String,
        #[command(flatten)]
        to: ExportTo,
    },
    /// Carry a chat over to another space: a new chat there gets all of
    /// it as a file and goes on from it; this one stays.
    #[command(hide = true)]
    Move {
        space: String,
        chat: String,
        to: String,
    },
}

/// What goes with a message to Codex besides its text.
#[derive(clap::Args)]
struct CodexWith {
    /// A file to add (saved in the space's .uploads; a picture is shown
    /// to the model). Repeat for more.
    #[arg(long = "file")]
    files: Vec<std::path::PathBuf>,
    /// The model, from here on in this chat (see `models`).
    #[arg(long)]
    model: Option<String>,
    /// The reasoning effort, from here on in this chat.
    #[arg(long)]
    effort: Option<String>,
}

#[derive(Subcommand)]
enum SecretCmd {
    /// A space's secrets, or every space's: where they are, when set, and
    /// whether one was seen in a chat.
    Ls { space: Option<String> },
    /// Set a secret (new, or a new value): the value is read from standard
    /// input (or asked for, hidden, on a terminal).
    Set {
        space: String,
        name: String,
        /// A machine to put it on (repeat; default: all the space's set-up
        /// Linux machines).
        #[arg(long = "host")]
        hosts: Vec<String>,
        /// A systemd unit to restart when it changes.
        #[arg(long, default_value = "")]
        restart: String,
        /// Where to make a new one (shown when it must be replaced).
        #[arg(long, default_value = "")]
        url: String,
        #[arg(long, default_value = "")]
        note: String,
        /// Remind to replace it after this many days.
        #[arg(long, default_value_t = 0)]
        remind_days: u32,
    },
    /// Remove a secret, here and from its machines.
    Rm { space: String, name: String },
}

#[derive(Subcommand)]
enum CaCmd {
    /// The hub CA, the recovery key, the machines that trust them, and the
    /// latest certificates.
    Status,
    /// Make the recovery key and print its private half, once: keep it
    /// away from the hub (a password manager, paper). It lets you replace
    /// the hub CA after a break-in (thorn ca rotate --recovery-key FILE).
    Recovery {
        /// Make a new one; the old one stops working.
        #[arg(long)]
        replace: bool,
    },
    /// Make a new hub CA and send it to every machine (signed by the old
    /// one, or by the recovery key: after a break-in, use that).
    Rotate {
        #[arg(long)]
        recovery_key: Option<std::path::PathBuf>,
    },
    /// Send the CAs to trust to every machine, signed by the recovery key
    /// (for machines that no longer take the hub's certificates).
    Push {
        #[arg(long)]
        recovery_key: std::path::PathBuf,
    },
}

#[derive(Subcommand)]
enum TailscaleCmd {
    /// Whether it is installed, signed in, and on which tailnet.
    Status,
    /// Install it with Tailscale's own installer.
    Install,
    /// Sign the hub in to Tailscale (prints the sign-in link).
    Up,
    /// Turn Tailscale's web interface (port 5252 on the tailnet) on or off.
    Web {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
}

#[derive(Subcommand)]
enum NotifyCmd {
    /// Where notifications go.
    Show,
    /// Send them to an ntfy topic: https://ntfy.sh/<topic> or your own
    /// server. Without a URL: a new random topic on ntfy.sh.
    Set {
        url: Option<String>,
        /// Ask for an access token (for a protected topic).
        #[arg(long)]
        token: bool,
    },
    /// Stop sending them.
    Off,
    /// Send a test message.
    Test,
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// The settings and their values.
    Show,
    /// Change one, e.g. `thorn config set inbound.admin_from "100.64.0.2, 100.64.0.3"`.
    /// An empty value empties a list.
    Set { key: String, value: String },
}

#[derive(Subcommand)]
enum HostCmd {
    /// Register a machine, e.g. `thorn host add fig root@100.72.0.3`.
    Add {
        name: String,
        /// user@address (an IP address, e.g. its tailnet address).
        target: String,
        #[arg(long, default_value_t = 22)]
        port: u16,
        /// Accept the host keys without asking (only if you have compared the fingerprints).
        #[arg(long)]
        yes: bool,
    },
    /// Forget a machine (delete its spaces first).
    Rm { name: String },
    /// Rename a machine; its spaces stay (and reach it by the new name).
    Rename { old: String, new: String },
    /// List machines.
    Ls,
    /// Cut every space off from a machine, now.
    Block {
        name: String,
        /// Lift the block automatically after this long (30m, 2h, 1d).
        #[arg(long = "for", value_name = "DURATION")]
        duration: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Lift a block.
    Unblock { name: String },
    /// Print the authorized_keys line to install on the machine.
    Pubkey { name: String },
    /// Once the machine takes blackthorn's certificates: check that one
    /// alone logs in, then remove blackthorn's key line from it, so no
    /// long-lived key of the hub opens it.
    DropKey { name: String },
    /// Whether the key lines for a machine only work from the hub's
    /// addresses (from="...", on by default). Off for a machine on the
    /// internet that the hub reaches through NAT (it is off by itself for
    /// one added at a public address then), when you would rather not put
    /// it on your tailnet: the key works from anywhere.
    Limit {
        name: String,
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Check that blackthorn can log in, and learn the machine's OS.
    Check { name: String },
    /// Set a Linux machine up for logins of each space's own: bt-<id>, an
    /// ordinary user with /srv/<space> and its own containers (root, when
    /// given, through sudo), and bt-<id>-ro, which reads logs and runs
    /// read-only Docker commands; every command they run is recorded in
    /// /var/log/blackthorn there, which only root reads. Done through blackthorn's login there (root,
    /// or sudo without a password); or --print the script to run there as
    /// root (it also lets blackthorn's key log in as root), then run this
    /// again with --verify. Machines reached as root are set up by
    /// themselves.
    Setup {
        name: String,
        /// Print the setup script instead of running it.
        #[arg(long, conflicts_with = "verify")]
        print: bool,
        /// You ran the printed script yourself: check, then make the logins.
        #[arg(long)]
        verify: bool,
    },
    /// The name of `setup` before v0.12.
    #[command(hide = true)]
    Readonly {
        name: String,
        #[arg(long, default_value = "blackthorn")]
        user: String,
        #[arg(long, conflicts_with = "verify")]
        print: bool,
        #[arg(long)]
        verify: bool,
    },
    /// Re-read the machine's host keys (after reinstalling it).
    Rescan {
        name: String,
        #[arg(long)]
        yes: bool,
    },
    /// Give a machine a new address, login or port, e.g. its tailnet IP
    /// instead of its LAN one. Its spaces stay.
    SetAddress {
        name: String,
        /// user@address
        target: String,
        #[arg(long, default_value_t = 22)]
        port: u16,
        /// Accept the host keys without asking (only if you have compared the fingerprints).
        #[arg(long)]
        yes: bool,
        /// The machine was reinstalled: its host keys are not the ones
        /// recorded (compare them on it first).
        #[arg(long)]
        new_keys: bool,
    },
}

#[derive(Subcommand)]
enum WebCmd {
    /// Start the web UI (and at every boot).
    Enable,
    /// Stop the web UI.
    Disable,
    /// HTTPS for the web UI (needed for passkeys). Without options: show it.
    /// With your own certificate (e.g. certbot with a DNS challenge; renew
    /// it as usual, blackthorn picks it up):
    ///   thorn web https --cert /etc/letsencrypt/live/hub.example.com/fullchain.pem \
    ///                   --key /etc/letsencrypt/live/hub.example.com/privkey.pem --name hub.example.com
    /// Or from Tailscale (its own server, not Headscale): thorn web https --tailscale
    Https {
        #[arg(long, requires_all = ["key", "name"], conflicts_with_all = ["tailscale", "off"])]
        cert: Option<PathBuf>,
        #[arg(long, requires = "cert")]
        key: Option<PathBuf>,
        /// The name the certificate is for, which leads to the hub.
        #[arg(long)]
        name: Option<String>,
        #[arg(long, conflicts_with = "off")]
        tailscale: bool,
        /// Back to plain HTTP.
        #[arg(long)]
        off: bool,
    },
    /// Web UI accounts.
    #[command(subcommand)]
    User(WebUserCmd),
}

#[derive(Subcommand)]
enum WebUserCmd {
    /// Add an account: password plus authenticator app.
    Add {
        name: String,
        /// A hub admin (machines, settings, every space); otherwise it sees
        /// only the spaces shared with it (thorn share).
        #[arg(long)]
        admin: bool,
        #[arg(long, hide = true)]
        totp_secret: Option<String>,
    },
    /// Make an account a hub admin, or not.
    Admin {
        name: String,
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Remove an account.
    Rm { name: String },
    /// Rename an account.
    Rename { old: String, new: String },
    /// Remove a passkey (by its name or id, from `web user ls`).
    PasskeyRm { name: String, passkey: String },
    /// List accounts.
    Ls,
    /// Change an account's password.
    Passwd { name: String },
    /// Set up a new authenticator app (and new recovery codes).
    TotpReset { name: String },
}

#[derive(Subcommand)]
enum HardenCmd {
    /// Require a second factor for SSH logins; undone automatically unless confirmed.
    Ssh {
        /// Key plus a code from an authenticator app.
        #[arg(long)]
        totp: bool,
        /// A FIDO2 hardware key (ed25519-sk).
        #[arg(long)]
        fido: bool,
        /// The admin account (default: the one running sudo).
        #[arg(long)]
        user: Option<String>,
        /// Undo unless confirmed within this long.
        #[arg(long, default_value = "5m")]
        rollback_after: String,
        #[arg(long, hide = true)]
        totp_secret: Option<String>,
    },
    /// Keep the new SSH settings.
    Confirm,
    /// Restore the SSH settings from before.
    Undo,
}

#[derive(Subcommand)]
enum FirewallCmd {
    /// Reload the rules from the current state.
    Apply,
    /// Print the rules loaded in the kernel (or --planned: what apply would load).
    Show {
        #[arg(long)]
        planned: bool,
    },
}

fn parse_access(a: &str) -> state::Access {
    if a == "user" {
        state::Access::User
    } else {
        state::Access::Readonly
    }
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        // An error can carry what a space wrote (a tmux reply, a file).
        eprintln!("thorn: {}", sys::for_terminal(&format!("{e:#}")));
        std::process::exit(1);
    }
}

impl ChatCmd {
    fn space(&self) -> &str {
        match self {
            ChatCmd::Ls { space, .. }
            | ChatCmd::Show { space, .. }
            | ChatCmd::Rm { space, .. }
            | ChatCmd::Stop { space, .. }
            | ChatCmd::Send { space, .. }
            | ChatCmd::Resume { space, .. }
            | ChatCmd::Unqueue { space, .. }
            | ChatCmd::Answer { space, .. }
            | ChatCmd::Rename { space, .. }
            | ChatCmd::Archive { space, .. }
            | ChatCmd::Unarchive { space, .. }
            | ChatCmd::New { space, .. }
            | ChatCmd::Open { space, .. }
            | ChatCmd::Export { space, .. }
            | ChatCmd::Move { space, .. }
            | ChatCmd::Import { space, .. } => space,
        }
    }

    /// The same command for an agent behind a bridge.
    fn bridged(self) -> Result<BridgeChatCmd> {
        Ok(match self {
            ChatCmd::Ls { space, archived } => BridgeChatCmd::Chats { space, archived },
            ChatCmd::Show { space, id, turns } => BridgeChatCmd::Show {
                space,
                chat: id,
                turns,
            },
            ChatCmd::Rm { space, id } => BridgeChatCmd::Rm { space, chat: id },
            ChatCmd::Stop { space, id } => BridgeChatCmd::Stop { space, chat: id },
            ChatCmd::Send {
                space,
                id,
                text,
                with,
            } => BridgeChatCmd::Send {
                space,
                chat: id,
                text,
                with,
            },
            ChatCmd::Resume { space, id } => BridgeChatCmd::Resume { space, chat: id },
            ChatCmd::Unqueue { space, id, message } => BridgeChatCmd::Unqueue {
                space,
                chat: id,
                message,
            },
            ChatCmd::Answer {
                space,
                id,
                ask,
                decision,
                answers,
            } => BridgeChatCmd::Answer {
                space,
                chat: id,
                ask,
                decision,
                answers,
            },
            ChatCmd::Rename { space, id, name } => BridgeChatCmd::Rename {
                space,
                chat: id,
                name,
            },
            ChatCmd::Archive { space, id } => BridgeChatCmd::Archive { space, chat: id },
            ChatCmd::Unarchive { space, id } => BridgeChatCmd::Unarchive { space, chat: id },
            ChatCmd::New {
                space,
                name,
                message,
                with,
            } => BridgeChatCmd::New {
                space,
                text: message.ok_or_else(|| {
                    anyhow::anyhow!("a chat of this agent starts with a message: --message TEXT")
                })?,
                name,
                with,
            },
            ChatCmd::Export { space, id, to } => BridgeChatCmd::Export {
                space,
                chat: id,
                to,
            },
            ChatCmd::Move { space, id, to } => BridgeChatCmd::Move {
                space,
                chat: id,
                to,
            },
            ChatCmd::Open { .. } => anyhow::bail!(
                "open is for Claude's chats; another agent's chat goes on when you send to it"
            ),
            ChatCmd::Import { .. } => unreachable!("import is not about one agent"),
        })
    }
}

impl BridgeChatCmd {
    fn space(&self) -> &str {
        match self {
            BridgeChatCmd::Chats { space, .. }
            | BridgeChatCmd::Show { space, .. }
            | BridgeChatCmd::New { space, .. }
            | BridgeChatCmd::Send { space, .. }
            | BridgeChatCmd::Stop { space, .. }
            | BridgeChatCmd::Resume { space, .. }
            | BridgeChatCmd::Unqueue { space, .. }
            | BridgeChatCmd::Answer { space, .. }
            | BridgeChatCmd::Rename { space, .. }
            | BridgeChatCmd::Archive { space, .. }
            | BridgeChatCmd::Unarchive { space, .. }
            | BridgeChatCmd::Rm { space, .. }
            | BridgeChatCmd::Export { space, .. }
            | BridgeChatCmd::Move { space, .. } => space,
        }
    }
}

/// The chat commands, for `agent`'s chats where the space runs it, else
/// those of the only agent behind the hub's bridge.
fn chat_cmd(c: BridgeChatCmd, agent: &str) -> Result<()> {
    use space_cmd as s;
    let agent = bridge::prefer(c.space(), agent)?;
    let at = |space| bridge::At {
        space,
        agent: Some(&agent),
    };
    match c {
        BridgeChatCmd::Chats { space, archived } => s::codex_chats(at(&space), archived),
        BridgeChatCmd::Show { space, chat, turns } => s::codex_show(at(&space), &chat, turns),
        BridgeChatCmd::New {
            space,
            text,
            name,
            with,
        } => s::codex_new(
            at(&space),
            &text,
            name.as_deref(),
            &with.files,
            with.model,
            with.effort,
        ),
        BridgeChatCmd::Send {
            space,
            chat,
            text,
            with,
        } => s::codex_send(
            at(&space),
            &chat,
            &text,
            &with.files,
            with.model,
            with.effort,
        ),
        BridgeChatCmd::Stop { space, chat } => s::codex_stop(at(&space), &chat),
        BridgeChatCmd::Resume { space, chat } => s::codex_resume(at(&space), &chat),
        BridgeChatCmd::Unqueue {
            space,
            chat,
            message,
        } => s::codex_unqueue(at(&space), &chat, message),
        BridgeChatCmd::Answer {
            space,
            chat,
            ask,
            decision,
            answers,
        } => s::codex_answer(at(&space), &chat, ask, &decision, &answers),
        BridgeChatCmd::Rename { space, chat, name } => s::codex_rename(at(&space), &chat, &name),
        BridgeChatCmd::Archive { space, chat } => s::codex_archive(at(&space), &chat),
        BridgeChatCmd::Unarchive { space, chat } => s::codex_unarchive(at(&space), &chat),
        BridgeChatCmd::Rm { space, chat } => s::codex_delete(at(&space), &chat),
        BridgeChatCmd::Move { space, chat, to } => s::chat_move(at(&space), &chat, true, &to),
        BridgeChatCmd::Export { space, chat, to } => {
            s::chat_export(at(&space), &chat, true, &to.format, to.output.as_deref())
        }
    }
}

/// The chat commands for Claude's chats, which the hub reads off its
/// transcripts and types into its windows.
fn claude_chat_cmd(c: ChatCmd, agent: Option<&str>) -> Result<()> {
    use space_cmd as s;
    let no_with = |with: &CodexWith| {
        if with.files.is_empty() && with.model.is_none() && with.effort.is_none() {
            Ok(())
        } else {
            anyhow::bail!(
                "--file, --model and --effort are not for Claude's chats here: send /model or \
                 /effort as a message, and files from the chat's page"
            )
        }
    };
    let elsewhere = |what: &str| -> Result<()> {
        anyhow::bail!("Claude's chats are not {what} from the command line: use the chat's page")
    };
    match c {
        ChatCmd::Ls { archived: true, .. } => elsewhere("listed archived"),
        ChatCmd::Ls { space, .. } => s::chat_ls(&space),
        ChatCmd::Show { space, id, .. } => {
            s::chat_export(bridge::At::new(&space, None), &id, false, "md", None)
        }
        ChatCmd::Rm { space, id } => s::chat_rm(&space, &id),
        ChatCmd::Stop { space, id } => s::chat_stop(&space, &id),
        ChatCmd::Send {
            space,
            id,
            text,
            with,
        } => {
            no_with(&with)?;
            s::chat_send(&space, &id, &text)
        }
        ChatCmd::New {
            space,
            name,
            message,
            with,
        } => {
            no_with(&with)?;
            s::chat_new(&space, agent, name.as_deref(), message.as_deref())
        }
        ChatCmd::Open { space, id } => s::chat_open(&space, Some(&id), None),
        ChatCmd::Move { space, id, to } => {
            s::chat_move(bridge::At::new(&space, None), &id, false, &to)
        }
        ChatCmd::Import { space, file } => s::chat_import(&space, &file),
        ChatCmd::Export { space, id, to } => s::chat_export(
            bridge::At::new(&space, None),
            &id,
            false,
            &to.format,
            to.output.as_deref(),
        ),
        ChatCmd::Resume { .. } | ChatCmd::Unqueue { .. } => {
            anyhow::bail!("Claude's chats keep no queue on the hub")
        }
        ChatCmd::Answer { .. } => elsewhere("answered"),
        ChatCmd::Rename { .. } => elsewhere("renamed"),
        ChatCmd::Archive { .. } | ChatCmd::Unarchive { .. } => elsewhere("archived"),
    }
}

fn run(cli: Cli) -> Result<()> {
    use space_cmd as s;
    match cli.cmd {
        Cmd::Init {
            claude_from,
            no_web,
        } => init_cmd::init(init_cmd::InitOpts {
            claude_from,
            no_web,
        }),
        Cmd::Status { json } => view_cmd::status(json),
        Cmd::Doctor { report } => doctor::run(report),
        Cmd::Ls => s::ls(),
        Cmd::New {
            host,
            agents,
            name,
            single,
            local,
            rc_name,
            args,
            access,
            root,
        } => s::new(ops::NewSpace {
            host,
            agents,
            name,
            single,
            local,
            rc_name,
            args,
            agent_args: Default::default(),
            access: access.as_deref().map(parse_access),
            root,
            owner: None,
        }),
        Cmd::Login {
            name,
            agent,
            api_key,
        } => s::login(&name, agent.as_deref(), api_key),
        Cmd::Agent(c) => match c {
            AgentCmd::Ls { space } => s::agent_ls(&space),
            AgentCmd::Add {
                space,
                agent,
                account,
            } => s::agent_add(&space, &agent, account.as_deref()),
            AgentCmd::Rename { space, agent, name } => {
                s::agent_rename(&space, &agent, name.as_deref().unwrap_or(""))
            }
            AgentCmd::Mail { space, state } => s::agent_mail(&space, state.as_deref()),
            AgentCmd::ShareChats { space, state } => s::agent_share_chats(&space, state == "on"),
            AgentCmd::Status { agent } => config_cmd::agent_status(agent.as_deref()),
            AgentCmd::Install { agent } => config_cmd::agent_install(&agent),
            AgentCmd::Rm {
                space,
                agent,
                purge,
            } => s::agent_rm(&space, &agent, purge),
        },
        Cmd::Rm {
            name,
            purge,
            purge_data,
        } => s::rm(&name, purge, purge_data),
        Cmd::Rename { old, new, rc_name } => s::rename(&old, &new, rc_name),
        Cmd::Start { names, all, agent } => {
            s::control(Action::Start, &names, all, agent.as_deref())
        }
        Cmd::Stop { names, all, agent } => s::control(Action::Stop, &names, all, agent.as_deref()),
        Cmd::Restart { names, all, agent } => {
            s::control(Action::Restart, &names, all, agent.as_deref())
        }
        Cmd::Access { name, access, host } => {
            s::login_as(&name, host.as_deref(), parse_access(&access))
        }
        Cmd::Root {
            name,
            host,
            take,
            duration,
            forever,
            ask,
            off,
        } => s::root(
            &name,
            host.as_deref(),
            take,
            duration.as_deref(),
            forever,
            ask,
            off,
        ),
        Cmd::Connect { name, host, access } => {
            s::connect(&name, &host, access.as_deref().map(parse_access))
        }
        Cmd::Disconnect { name, host } => s::disconnect(&name, &host),
        Cmd::Approvals { all } => s::approvals(all),
        Cmd::Approve { id } => s::decide(&id, true, None),
        Cmd::Deny { id, reason } => s::decide(&id, false, reason.as_deref()),
        Cmd::AsksWatch => asks::run(),
        Cmd::Log { name, lines } => s::log(&name, lines),
        Cmd::Attach { name, agent } => s::attach(&name, agent.as_deref()),
        Cmd::Screen { name, agent } => s::screen(&name, agent.as_deref()),
        Cmd::Send {
            name,
            agent,
            text,
            key,
            no_enter,
        } => s::send(
            &name,
            agent.as_deref(),
            text.as_deref(),
            key.as_deref(),
            no_enter,
        ),
        Cmd::Remote { name, state } => s::remote(&name, state == "on"),
        Cmd::Share {
            name,
            account,
            level,
        } => s::share(&name, &account, &level),
        Cmd::Owner { name, account, hub } => {
            s::owner(&name, if hub { None } else { account.as_deref() })
        }
        // Any agent's: it starts a chat that reads the file.
        Cmd::Chat {
            cmd: ChatCmd::Import { space, file },
            ..
        } => s::chat_import(&space, &file),
        Cmd::Chat { agent, cmd } => match (s::chat_agent(cmd.space(), agent.as_deref())?, cmd) {
            (s::Whose::Bridged(agent), c) => chat_cmd(c.bridged()?, &agent),
            (s::Whose::Claude(agent), c) => claude_chat_cmd(c, agent.as_deref()),
        },

        Cmd::Export {
            file,
            password,
            no_password,
        } => {
            use std::io::IsTerminal;
            let ask = !password && !no_password && std::io::stdin().is_terminal();
            let password = if password
                || (ask && seal::ask_yes("Protect the export with a password? [Y/n] ", true)?)
            {
                let p = seal::read_password("Password: ")?;
                if std::io::stdin().is_terminal() && seal::read_password("Again: ")? != p {
                    anyhow::bail!("the passwords differ");
                }
                Some(p)
            } else {
                None
            };
            let m = backup::export(&file, password.as_deref())?;
            println!(
                "exported blackthorn {} ({} space(s)) to {}{}",
                m.version,
                m.owners.len(),
                file.display(),
                if password.is_some() {
                    ", with a password"
                } else {
                    ""
                }
            );
            if password.is_some() {
                println!("it cannot be imported without the password: there is no way back if it is lost");
            } else {
                println!("it holds every key and Claude login on this hub; keep it like one");
            }
            println!("import it with this version or a later one: sudo thorn import FILE");
            Ok(())
        }
        Cmd::Import { file, replace } => {
            let password = if backup::sealed(&file)? {
                Some(seal::read_password("The export's password: ")?)
            } else {
                None
            };
            let r = backup::import(&file, replace, password.as_deref())?;
            println!(
                "imported blackthorn {} from {}: {} space(s), {} machine(s)",
                r.manifest.version, r.manifest.hostname, r.spaces, r.hosts
            );
            if !r.started.is_empty() {
                println!("started: {}", r.started.join(", "));
            }
            for p in &r.before {
                println!("what was here before: {}", p.display());
            }
            Ok(())
        }
        Cmd::Update {
            rollback: true,
            yes,
            ..
        } => config_cmd::rollback(yes),
        Cmd::Update { check, .. } => config_cmd::update(check),
        Cmd::Secret(c) => match c {
            SecretCmd::Ls { space } => secret_ls(space.as_deref()),
            SecretCmd::Set {
                space,
                name,
                hosts,
                restart,
                url,
                note,
                remind_days,
            } => {
                use std::io::{IsTerminal, Read};
                let value = if std::io::stdin().is_terminal() {
                    seal::read_password(&format!("value of {name} (not shown): "))?
                } else {
                    let mut v = String::new();
                    std::io::stdin().read_to_string(&mut v)?;
                    v
                };
                let o = secrets::Options {
                    hosts,
                    restart,
                    url,
                    note,
                    remind_days,
                };
                let by = format!(
                    "hub:{}",
                    std::env::var("SUDO_USER").unwrap_or_else(|_| "root".into())
                );
                for l in secrets::set(
                    &space,
                    &name,
                    value.trim_end_matches(['\r', '\n']).as_bytes(),
                    &o,
                    &by,
                )? {
                    println!("{l}");
                }
                Ok(())
            }
            SecretCmd::Rm { space, name } => {
                let by = format!(
                    "hub:{}",
                    std::env::var("SUDO_USER").unwrap_or_else(|_| "root".into())
                );
                for l in secrets::remove(&space, &name, &by)? {
                    println!("{l}");
                }
                Ok(())
            }
        },
        Cmd::Ca(c) => match c {
            CaCmd::Status => ca_status(),
            CaCmd::Recovery { replace } => {
                let key = ca::make_recovery(replace)?;
                println!(
                    "The recovery key. Keep it away from this hub (a password manager, or on paper);\n\
                     it is not stored here. Machines learn to trust it as they are reached.\n"
                );
                print!("{key}");
                Ok(())
            }
            CaCmd::Rotate { recovery_key } => {
                let (ok, failed) = ca::rotate(recovery_key.as_deref())?;
                ca_report(&ok, &failed);
                Ok(())
            }
            CaCmd::Push { recovery_key } => {
                let (ok, failed) = ca::push(&recovery_key)?;
                ca_report(&ok, &failed);
                Ok(())
            }
        },
        Cmd::Claude(c) => match c {
            ClaudeCmd::Status => config_cmd::agent_status(Some(config::CLAUDE)),
            ClaudeCmd::Install => config_cmd::agent_install(config::CLAUDE),
            ClaudeCmd::Remote { space, state } => s::claude_remote(&space, state.as_deref()),
        },
        Cmd::Codex(c) => match c {
            CodexCmd::Status => config_cmd::agent_status(Some(config::CODEX)),
            CodexCmd::Install => config_cmd::agent_install(config::CODEX),
            CodexCmd::Chat(c) => chat_cmd(c, config::CODEX),
            CodexCmd::Models { space } => {
                let agent = bridge::prefer(&space, config::CODEX)?;
                s::codex_models(bridge::At::new(&space, Some(&agent)))
            }
            CodexCmd::Remote { space, state } => s::codex_remote(&space, state.as_deref()),
            CodexCmd::Pair { space } => s::codex_pair(&space),
            CodexCmd::Devices { space } => s::codex_devices(&space),
            CodexCmd::Unpair { space, device } => s::codex_unpair(&space, &device),
        },
        Cmd::Antigravity(c) => match c {
            AntigravityCmd::Status => config_cmd::agent_status(Some(config::ANTIGRAVITY)),
            AntigravityCmd::Install => config_cmd::agent_install(config::ANTIGRAVITY),
            AntigravityCmd::Allow { space, level } => s::auto_allow(&space, level.as_deref()),
            AntigravityCmd::Remote { space, state, name } => {
                s::antigravity_remote(&space, state.as_deref(), name.as_deref())
            }
            AntigravityCmd::Chat(c) => chat_cmd(c, config::ANTIGRAVITY),
            AntigravityCmd::Models { space } => {
                let agent = bridge::prefer(&space, config::ANTIGRAVITY)?;
                s::codex_models(bridge::At::new(&space, Some(&agent)))
            }
        },
        Cmd::Tailscale(t) => match t {
            TailscaleCmd::Status => config_cmd::tailscale_status(),
            TailscaleCmd::Install => config_cmd::tailscale_install(),
            TailscaleCmd::Up => config_cmd::tailscale_up(),
            TailscaleCmd::Web { state } => {
                println!("{}", ops::tailscale_web(state == "on")?);
                Ok(())
            }
        },
        Cmd::Notify(n) => match n {
            NotifyCmd::Show => notify::cmd_show(),
            NotifyCmd::Set { url, token } => notify::cmd_set(url, token),
            NotifyCmd::Off => notify::cmd_off(),
            NotifyCmd::Test => notify::cmd_test(),
        },
        Cmd::Config(c) => match c {
            ConfigCmd::Show => config_cmd::show(),
            ConfigCmd::Set { key, value } => config_cmd::set(&key, &value),
        },
        Cmd::Host(h) => match h {
            HostCmd::Add {
                name,
                target,
                port,
                yes,
            } => host_cmd::add(&name, &target, port, yes),
            HostCmd::Rm { name } => host_cmd::rm(&name),
            HostCmd::Rename { old, new } => host_cmd::rename(&old, &new),
            HostCmd::Ls => host_cmd::ls(),
            HostCmd::Block {
                name,
                duration,
                reason,
            } => host_cmd::block(&name, duration.as_deref(), reason),
            HostCmd::Unblock { name } => host_cmd::unblock(&name),
            HostCmd::Pubkey { name } => host_cmd::pubkey(&name),
            HostCmd::DropKey { name } => {
                ca::drop_key(&name)?;
                println!("{name} now takes only certificates from blackthorn's management login");
                Ok(())
            }
            HostCmd::Limit { name, state } => {
                sys::require_root()?;
                println!("{}", ops::host_open_from(&name, state == "off")?);
                host_cmd::pubkey(&name)
            }
            HostCmd::Check { name } => host_cmd::check(&name),
            HostCmd::Rescan { name, yes } => host_cmd::rescan(&name, yes),
            HostCmd::Setup {
                name,
                print,
                verify,
            } => host_cmd::setup(&name, print, verify),
            HostCmd::Readonly {
                name,
                user: _,
                print,
                verify,
            } => host_cmd::readonly(&name, print, verify),
            HostCmd::SetAddress {
                name,
                target,
                port,
                yes,
                new_keys,
            } => host_cmd::set_address(&name, &target, port, yes, new_keys),
        },
        Cmd::Web(w) => match w {
            WebCmd::Enable => web_cmd::enable(),
            WebCmd::Disable => web_cmd::disable(),
            WebCmd::Https {
                cert,
                key,
                name,
                tailscale,
                off,
            } => web_cmd::https(if off {
                web_cmd::Https::Off
            } else if tailscale {
                web_cmd::Https::Tailscale { name }
            } else {
                match (cert, key, name) {
                    (Some(cert), Some(key), Some(name)) => {
                        web_cmd::Https::Files { cert, key, name }
                    }
                    _ => web_cmd::Https::Show,
                }
            }),
            WebCmd::User(u) => match u {
                WebUserCmd::Add {
                    name,
                    admin,
                    totp_secret,
                } => web_cmd::user_add(&name, totp_secret, admin),
                WebUserCmd::Admin { name, state } => web_cmd::user_admin(&name, state == "on"),
                WebUserCmd::Rm { name } => web_cmd::user_rm(&name),
                WebUserCmd::Rename { old, new } => web_cmd::user_rename(&old, &new),
                WebUserCmd::PasskeyRm { name, passkey } => {
                    web_cmd::user_passkey_rm(&name, &passkey)
                }
                WebUserCmd::Ls => web_cmd::user_ls(),
                WebUserCmd::Passwd { name } => web_cmd::user_passwd(&name),
                WebUserCmd::TotpReset { name } => web_cmd::user_totp_reset(&name),
            },
        },
        Cmd::Harden(h) => match h {
            HardenCmd::Ssh {
                totp,
                fido,
                user,
                rollback_after,
                totp_secret,
            } => harden::ssh(harden::Opts {
                totp,
                fido,
                user,
                rollback_after,
                totp_secret,
            }),
            HardenCmd::Confirm => harden::confirm(),
            HardenCmd::Undo => harden::undo(),
        },
        Cmd::Firewall(f) => match f {
            FirewallCmd::Apply => init_cmd::firewall_apply(),
            FirewallCmd::Show { planned } => init_cmd::firewall_show(planned),
        },
        Cmd::Apply => init_cmd::apply_all(),
        Cmd::Run { key } => runner::run(&key),
        Cmd::CodexBridge { key } => codex_bridge::run(&key),
        Cmd::AcpBridge { key } => acp_bridge::run(&key),
        Cmd::LoadKeys { key } => init_cmd::load_keys(&key),
        Cmd::Tick => init_cmd::tick(),
        Cmd::Updated { failed, from } => config_cmd::updated(failed, &from),
        Cmd::Registry { agent, platform } => {
            use std::io::Read as _;
            let mut text = String::new();
            std::io::stdin().take(8 << 20).read_to_string(&mut text)?;
            let (version, url, sum) = ops::registry_entry(&text, &agent, &platform)?;
            println!("{version} {url} {sum}");
            Ok(())
        }
        Cmd::Certs => init_cmd::certs_tick(),
        Cmd::Api => api::serve(),
        Cmd::WebServe => web::serve(),
        Cmd::Totp { secret } => web_cmd::totp(&secret),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn new_takes_a_host_and_agent_args() {
        let cli = Cli::try_parse_from([
            "thorn",
            "new",
            "fig",
            "--agent",
            "aider",
            "--arg=--permission-mode",
            "--arg",
            "acceptEdits",
        ])
        .unwrap();
        match cli.cmd {
            Cmd::New {
                host, agents, args, ..
            } => {
                assert_eq!(host, "fig");
                assert_eq!(agents, vec!["aider"]);
                assert_eq!(args, vec!["--permission-mode", "acceptEdits"]);
            }
            _ => panic!("wrong command"),
        }
    }

    /// Every operation the web API offers has a command here (the CLI is the
    /// fallback when the web UI is down, so it must not lack anything).
    #[test]
    fn every_api_operation_has_a_command() {
        let cmd = Cli::command();
        let has = |path: &[&str]| {
            let mut c = &cmd;
            for p in path {
                match c.find_subcommand(p) {
                    Some(s) => c = s,
                    None => return false,
                }
            }
            true
        };
        let table: &[(&str, &[&str])] = &[
            ("overview", &["status"]),
            ("space_new", &["new"]),
            ("space_rm", &["rm"]),
            ("space_rename", &["rename"]),
            ("space_control", &["restart"]),
            ("space_screen", &["screen"]),
            ("space_send", &["send"]),
            ("login_start", &["login"]),
            ("login_finish", &["login"]),
            ("login_cancel", &["login"]),
            ("login_screen", &["login"]),
            ("login_send", &["login"]),
            ("space_connect", &["connect"]),
            ("space_disconnect", &["disconnect"]),
            ("host_scan", &["host", "add"]),
            ("host_add", &["host", "add"]),
            ("host_rm", &["host", "rm"]),
            ("host_block", &["host", "block"]),
            ("host_unblock", &["host", "unblock"]),
            ("host_pubkey", &["host", "pubkey"]),
            ("host_check", &["host", "check"]),
            ("host_rescan", &["host", "rescan"]),
            ("host_rescan_confirm", &["host", "rescan"]),
            ("host_move_scan", &["host", "set-address"]),
            ("host_move", &["host", "set-address"]),
            ("config_show", &["config", "show"]),
            ("config_set", &["config", "set"]),
            ("tailnet_peers", &["config", "show"]),
            ("tailscale_show", &["tailscale", "status"]),
            ("tailscale_install", &["tailscale", "install"]),
            ("tailscale_up", &["tailscale", "up"]),
            ("tailscale_web", &["tailscale", "web"]),
            ("chat_list", &["chat", "ls"]),
            ("chat_rm", &["chat", "rm"]),
            ("chat_stop", &["chat", "stop"]),
            ("chat_send", &["chat", "send"]),
            ("chat_export", &["chat", "export"]),
            ("chat_move", &["chat", "move"]),
            ("chat_import", &["chat", "import"]),
            ("space_share", &["share"]),
            ("space_owner", &["owner"]),
            ("space_remote", &["remote"]),
            ("space_share_chats", &["agent", "share-chats"]),
            ("agent_rename", &["agent", "rename"]),
            ("space_mail", &["agent", "mail"]),
            ("mail_list", &["agent", "mail"]),
            ("update_check", &["update"]),
            ("update", &["update"]),
            ("account", &["web", "user", "ls"]),
            ("account_password", &["web", "user", "passwd"]),
            ("account_totp_begin", &["web", "user", "totp-reset"]),
            ("account_totp_finish", &["web", "user", "totp-reset"]),
            ("chat_open", &["chat", "new"]),
            ("host_rename", &["host", "rename"]),
            ("account_rename", &["web", "user", "rename"]),
            ("notify_show", &["notify", "show"]),
            ("notify_set", &["notify", "set"]),
            ("notify_test", &["notify", "test"]),
            ("passkey_rm", &["web", "user", "passkey-rm"]),
            ("space_access", &["access"]),
            ("space_root", &["root"]),
            ("space_root_off", &["root"]),
            ("ask_list", &["approvals"]),
            ("ask_decide", &["approve"]),
            ("host_setup", &["host", "setup"]),
            ("activity", &["log"]),
            ("login_api_key", &["login"]),
            ("ca_show", &["ca", "status"]),
            ("secret_list", &["secret", "ls"]),
            ("secret_all", &["secret", "ls"]),
            ("secret_set", &["secret", "set"]),
            ("secret_rm", &["secret", "rm"]),
            ("ca_recovery", &["ca", "recovery"]),
            ("host_drop_key", &["host", "drop-key"]),
            ("host_open_from", &["host", "limit"]),
            ("claude_show", &["claude", "status"]),
            ("claude_install", &["claude", "install"]),
            ("antigravity_show", &["antigravity", "status"]),
            ("antigravity_install", &["antigravity", "install"]),
            ("agent_auto_allow", &["antigravity", "allow"]),
            ("antigravity_remote_set", &["antigravity", "remote"]),
            ("antigravity_name", &["antigravity", "remote"]),
            ("codex_show", &["codex", "status"]),
            ("program_show", &["agent", "status"]),
            ("program_install", &["agent", "install"]),
            ("codex_install", &["codex", "install"]),
            ("codex_chats", &["codex", "chats"]),
            ("codex_feed", &["codex", "show"]),
            ("codex_new", &["codex", "new"]),
            ("codex_send", &["codex", "send"]),
            ("codex_upload", &["codex", "send"]),
            ("codex_models", &["codex", "models"]),
            ("codex_stop", &["codex", "stop"]),
            ("codex_resume", &["codex", "resume"]),
            ("codex_unqueue", &["codex", "unqueue"]),
            ("codex_answer", &["codex", "answer"]),
            ("codex_rename", &["codex", "rename"]),
            ("codex_archive", &["codex", "archive"]),
            ("codex_unarchive", &["codex", "unarchive"]),
            ("codex_delete", &["codex", "rm"]),
            ("codex_remote", &["codex", "remote"]),
            ("codex_remote_set", &["codex", "remote"]),
            ("codex_pair", &["codex", "pair"]),
            ("codex_devices", &["codex", "devices"]),
            ("codex_unpair", &["codex", "unpair"]),
            ("agent_add", &["agent", "add"]),
            ("agent_rm", &["agent", "rm"]),
        ];
        // Operations that exist only because of the web: sessions.
        // Passkeys are made and used in a browser, and an account's
        // language is the web pages' (the hub's is `thorn config`).
        let web_only = [
            "web_config",
            "lang_set",
            "login",
            "logout",
            "whoami",
            "passkey_begin",
            "passkey_login",
            "passkey_add",
            "account_names",
            "session_list",
            "session_end",
            "session_end_others",
            "chat_unlock",
            "chat_feed",
            "chat_commands",
            "chat_upload",
            "chat_key",
            "chat_picture",
        ];
        for (op, path) in table {
            assert!(has(path), "{op}: missing thorn {}", path.join(" "));
        }
        for op in api::all_op_names() {
            assert!(
                web_only.contains(&op.as_str()) || table.iter().any(|(o, _)| *o == op),
                "API operation {op} has no CLI command in this table"
            );
        }
    }
}
