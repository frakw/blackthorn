//! /var/lib/blackthorn/state.toml: the hosts and spaces blackthorn manages.
//! Only `thorn` writes it, always while holding the state lock.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct State {
    pub hosts: BTreeMap<String, Host>,
    pub spaces: BTreeMap<String, Space>,
    /// Bridges between spaces (v0.2 to v0.15), now spaces of several
    /// machines: read and dropped.
    #[serde(rename = "bridges", skip_serializing)]
    old_bridges: Vec<toml::Value>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    #[default]
    Linux,
    Macos,
    /// Windows, its SSH server running commands in cmd.exe (its default).
    Windows,
    /// Windows, its SSH server running commands in PowerShell.
    #[serde(rename = "windows-powershell")]
    WindowsPowershell,
}

impl Os {
    pub fn describe(self) -> &'static str {
        match self {
            Os::Linux => "Linux",
            Os::Macos => {
                "macOS (zsh, BSD userland: flags of sed, grep, date, stat differ from GNU)"
            }
            Os::Windows => {
                "Windows (commands run in cmd.exe: no POSIX tools; for PowerShell, \
                 `ssh <host> 'powershell -NoProfile -Command \"...\"'`; paths like C:\\Users)"
            }
            Os::WindowsPowershell => {
                "Windows (commands run in PowerShell: no POSIX tools; paths like C:\\Users)"
            }
        }
    }

    pub fn windows(self) -> bool {
        matches!(self, Os::Windows | Os::WindowsPowershell)
    }

    /// "Linux", "macOS", "Windows": for sentences.
    pub fn short(self) -> &'static str {
        match self {
            Os::Linux => "Linux",
            Os::Macos => "macOS",
            Os::Windows | Os::WindowsPowershell => "Windows",
        }
    }

    /// What `echo %OS%` and `echo $env:OS` print: on Windows, the shell
    /// its SSH server runs commands in expands one of them to
    /// "Windows_NT" (cmd.exe the first, PowerShell the second). Windows'
    /// sshd already wraps a command in `cmd /c "..."`, so nothing here may
    /// start another cmd with quotes of its own.
    pub fn from_windows(cmd_echo: &str, ps_echo: &str) -> Option<Os> {
        if cmd_echo.trim() == "Windows_NT" {
            Some(Os::Windows)
        } else if ps_echo.trim() == "Windows_NT" {
            Some(Os::WindowsPowershell)
        } else {
            None
        }
    }

    /// From the output of `uname -s`.
    pub fn from_uname(s: &str) -> Option<Os> {
        match s.trim() {
            "Linux" => Some(Os::Linux),
            "Darwin" => Some(Os::Macos),
            _ => None,
        }
    }
}

impl std::fmt::Display for Os {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Os::Linux => "linux",
            Os::Macos => "macos",
            Os::Windows => "windows",
            Os::WindowsPowershell => "windows (PowerShell)",
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub address: IpAddr,
    pub port: u16,
    pub user: String,
    /// The host's public keys as "<type> <base64>", recorded when it was
    /// added. Spaces refuse any other key.
    #[serde(default)]
    pub host_keys: Vec<String>,
    /// Learned by `thorn host check` (uname -s).
    #[serde(default)]
    pub os: Os,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<Block>,
    /// The shared read-only login of v0.7 to v0.11 (`thorn host readonly`,
    /// e.g. "blackthorn"), with a key of its own. Removed once the machine
    /// is set up for logins of each space's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readonly: Option<String>,
    /// When it was set up for logins of each space's own (`thorn host
    /// setup`). None: its spaces use the machine's own logins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<u64>,
    /// Which version of the setup it has (`logins::SETUP_VERSION`); older
    /// ones are set up again.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub setup_version: u32,
    /// Whether the setup found rootless Docker possible there.
    #[serde(default, skip_serializing_if = "is_false")]
    pub rootless_docker: bool,
    /// The spaces with logins of their own there, by space key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accounts: BTreeMap<String, Account>,
    /// Changes the machine still needs (it could not be reached), retried
    /// every minute.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<Pending>,
    /// Why setting it up failed last, and when (retried hourly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<Problem>,
    /// Its sshd takes blackthorn's certificates (see ca.rs).
    #[serde(default, skip_serializing_if = "is_false")]
    pub ca: bool,
    /// Why it does not, as its setup found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_problem: Option<String>,
    /// blackthorn's management key line is gone from it: only a
    /// certificate logs in.
    #[serde(default, skip_serializing_if = "is_false")]
    pub key_dropped: bool,
    /// Its key lines and certificates carry no `from="..."` limit: a
    /// machine on the internet that the hub reaches through NAT, where the
    /// hub cannot know the address it shows (see ops::from_for).
    #[serde(default, skip_serializing_if = "is_false")]
    pub open_from: bool,
}

/// A space's logins on a machine: `bt-<key>` (user, and root with sudo)
/// and `bt-<key>-ro` (read-only). Before v0.16 a machine reached through a
/// bridge had the read-only one alone.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// Has `bt-<key>` too.
    #[serde(default, skip_serializing_if = "is_false")]
    pub full: bool,
    /// Its folder there, /srv/<srv> (the space's name when it was made).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srv: Option<String>,
    /// Its logins take certificates (their names are there), not keys.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ca: bool,
}

/// Why a space cannot reach one of its machines right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    /// Blocked by the administrator for a time.
    Blocked,
    /// The machine was set up for logins of each space's own, and this
    /// space's are not made yet (or could not be: the machine's page says
    /// why).
    NotReady,
    /// Its access there does not match a login the machine has.
    NoLogin,
}

impl Unavailable {
    /// Words for a host name that does not resolve: what ssh shows when
    /// the space tries it anyway.
    pub fn label(self) -> &'static str {
        match self {
            Unavailable::Blocked => "blocked-by-the-administrator",
            Unavailable::NotReady => "own-login-not-ready-yet",
            Unavailable::NoLogin => "no-login-for-this-space",
        }
    }
}

/// Work a machine still needs from the hub.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "do", rename_all = "kebab-case")]
pub enum Pending {
    /// Make a space's logins there (`full`: the user one too). With
    /// `keep`: until they are made (and log in), the space keeps logging in
    /// as it did before the machine was set up, so a setup in the middle
    /// of its work does not take the machine away from it.
    Accounts {
        key: String,
        full: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        keep: bool,
    },
    /// Take a space's root away (sudo) and end its sessions.
    Revoke { key: String },
    /// Remove a space's logins (and, with `purge`, its /srv folder).
    Remove {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        srv: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        purge: bool,
    },
    /// Send the certificate authorities to trust (one was added or
    /// replaced).
    Trust,
    /// Put a space's secret there (its latest version).
    Secret { key: String, name: String },
    /// Remove a space's secret from there.
    SecretRm { key: String, name: String },
}

impl Pending {
    /// The space it is for ("" for the machine's own).
    pub fn key(&self) -> &str {
        match self {
            Pending::Accounts { key, .. }
            | Pending::Revoke { key }
            | Pending::Remove { key, .. }
            | Pending::Secret { key, .. }
            | Pending::SecretRm { key, .. } => key,
            Pending::Trust => "",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Problem {
    pub at: u64,
    pub text: String,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// What an account may do with a space. Hub admins may do everything.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Read its chats, terminal and state.
    View,
    /// Also type into its chats, answer Claude, start and stop chats and
    /// the space.
    Use,
    /// Also change its settings, machines and access, share it, delete it.
    Manage,
    /// Its owner (or a hub admin): also give it to another account.
    Owner,
}

impl std::fmt::Display for Level {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Level::View => "view",
            Level::Use => "use",
            Level::Manage => "manage",
            Level::Owner => "owner",
        })
    }
}

impl std::str::FromStr for Level {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "view" => Level::View,
            "use" => Level::Use,
            "manage" => Level::Manage,
            _ => anyhow::bail!("a share is view, use or manage, not {s:?}"),
        })
    }
}

/// A space's usual login on its machine, below any root it is given for
/// a time.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// Before v0.12: the machine's admin login. Read once, then turned
    /// into User with root (see `State::upgrade`).
    #[default]
    Admin,
    /// Look, do not touch.
    Readonly,
    /// An ordinary user: its own files and containers.
    User,
}

impl Access {
    pub fn tier(self) -> Tier {
        match self {
            Access::Readonly => Tier::ReadOnly,
            Access::User => Tier::User,
            Access::Admin => Tier::Root,
        }
    }
}

impl std::fmt::Display for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.tier().fmt(f)
    }
}

impl std::str::FromStr for Access {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "read-only" | "readonly" | "ro" => Access::Readonly,
            "user" => Access::User,
            _ => bail!("a usual login is read-only or user, not {s:?} (root is given for a time: thorn root)"),
        })
    }
}

/// How far a space goes on a machine.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum Tier {
    ReadOnly,
    User,
    Root,
}

impl std::fmt::Display for Tier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Tier::ReadOnly => "read-only",
            Tier::User => "user",
            Tier::Root => "root",
        })
    }
}

/// Root given to a space, until a time or (None) until taken back.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub since: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// Root on approval: it logs in as its user login, and each command it
    /// wants run as root waits for someone to approve it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ask: bool,
}

impl Root {
    pub fn active(&self, now: u64) -> bool {
        self.until.map_or(true, |u| now < u)
    }
}

/// How a space logs in to a machine it can reach.
#[derive(Debug, Clone, PartialEq)]
pub struct Login<'a> {
    pub host: &'a str,
    pub h: &'a Host,
    pub user: String,
    /// The key file its agent holds for this login.
    pub key: std::path::PathBuf,
    pub tier: Tier,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Block {
    /// Unix seconds.
    pub since: u64,
    /// Unix seconds; None blocks until `thorn host unblock`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A space is what AI agents may do on one or more machines: its logins
/// there, keys and certificates, firewall rules, secrets and sharing. The
/// agents it runs (Claude, Codex, ...) each have a Unix user of their own
/// on the hub, so none can read another's sign-in or chats; on the
/// machines they all log in as the space.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Space {
    /// Stable identity on the machines: names its logins there
    /// (bt-<key>), its keys, certificates and secrets, and its activity
    /// log, so renaming a space touches none of them.
    pub key: String,
    /// The machines it works on, and how far it goes on each. All alike:
    /// none comes first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub machines: Vec<Machine>,
    /// Its agents, one of each kind.
    #[serde(default)]
    pub agents: Vec<Run>,
    /// Claude only: one Remote Control server with many chats (default), or
    /// a single conversation that can also be typed into on the terminal.
    #[serde(default)]
    pub mode: Mode,
    /// Claude only: reachable through Remote Control (the Claude app,
    /// claude.ai/code). Off: only from the hub itself, through its terminal
    /// (the web UI or `thorn attach`).
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub remote_control: bool,
    /// Its agents may read each other's chats: the hub keeps each a copy
    /// of the others' (`ops::peers_tick`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub share_chats: bool,
    /// Its agents have mailboxes, and may leave each other letters
    /// (`ops::mail_tick`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub mail: bool,
    /// Before v0.37 the space itself said whether Codex's and
    /// Antigravity's apps reach it: read once, then kept with each agent
    /// (`Run::remote`).
    #[serde(default, rename = "codex_remote", skip_serializing)]
    old_codex_remote: bool,
    #[serde(default, rename = "antigravity_remote", skip_serializing)]
    old_antigravity_remote: bool,
    #[serde(default, rename = "antigravity_name", skip_serializing)]
    old_antigravity_name: Option<String>,
    /// Name shown in Remote Control on your phone or laptop. The Claude app
    /// names the environment after the work folder, so it is also the
    /// name of each agent's work folder.
    pub rc_name: String,
    /// Claude only: the conversation a single-mode space resumes.
    pub conversation: String,
    pub created: u64,
    /// Before v0.20 a space ran one agent, its home and units named by the
    /// space's key: read once, then turned into its only agent.
    #[serde(default, rename = "agent", skip_serializing)]
    old_agent: Option<String>,
    #[serde(default, rename = "dir", skip_serializing)]
    old_dir: Option<String>,
    #[serde(default, rename = "args", skip_serializing)]
    old_args: Option<Vec<String>>,
    /// Before v0.16 a space had one machine: `host`, its usual login there
    /// (`access`) and root. Read once, then turned into `machines`.
    #[serde(default, rename = "host", skip_serializing)]
    old_host: Option<String>,
    #[serde(default, rename = "access", skip_serializing)]
    old_access: Option<Access>,
    #[serde(default, rename = "root", skip_serializing)]
    old_root: Option<Root>,
    /// Before v0.12: when a limited admin space stopped. Read once, then
    /// turned into root.
    #[serde(default, skip_serializing)]
    until: Option<u64>,
    /// The name a new conversation gets when it starts (single mode and
    /// spaces without Remote Control).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The web account that owns it; None: only hub admins (spaces made
    /// on the hub's command line, or before v0.11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Other accounts it is shared with, and how far.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shares: BTreeMap<String, Level>,
    /// The secrets its programs use (their values are sealed apart; see
    /// secrets.rs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<SecretMeta>,
}

/// One agent of a space's, running on the hub as its own Unix user.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Run {
    /// "claude", "codex", or the name of an agent in config.toml.
    pub agent: String,
    /// Names its Unix user here (bt-<key>), home, systemd units and
    /// ssh-agent. A space's first agent of before v0.20 has the space's
    /// own key.
    pub key: String,
    /// Its work folder in its home: the space's Remote Control name when
    /// it was made ("work" for spaces made before v0.6).
    pub dir: String,
    /// Extra arguments for it, e.g. ["--permission-mode", "acceptEdits"].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// An agent behind the hub's ACP bridge (Antigravity): which of its
    /// permission requests the bridge answers by itself.
    #[serde(default, skip_serializing_if = "AutoAllow::is_ask")]
    pub auto_allow: AutoAllow,
    /// Its maker's app reaching its chats, for the agents that have one
    /// (see agents::Remote; Claude's Remote Control is the space's own
    /// `remote_control`).
    #[serde(default, skip_serializing_if = "RemoteSet::is_unset")]
    pub remote: RemoteSet,
    /// Claude, one of several in a space: the conversation it resumes as
    /// a single-mode space's does, and the name a new one gets. (The
    /// space's first keeps them in `Space::conversation` and `title`.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// An agent's own app reaching its chats: Codex's (Settings >
/// Connections, on devices paired with a code from the hub, through
/// OpenAI's relay), Antigravity's (Remote Control, through Google: `agy
/// remote-control serve` runs beside the chats of the hub's page).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RemoteSet {
    /// Off unless turned on.
    #[serde(default, skip_serializing_if = "is_false")]
    pub on: bool,
    /// The name the app lists it under; the space's Remote Control name
    /// (rc_name) unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl RemoteSet {
    fn is_unset(&self) -> bool {
        *self == RemoteSet::default()
    }
}

/// Which permission requests of an agent behind the ACP bridge are
/// allowed without a person.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AutoAllow {
    /// None: each waits for someone on the hub.
    #[default]
    Ask,
    /// A command made only of ssh and scp to the space's machines, with
    /// plain options and no local files outside /tmp (see
    /// acp_bridge::only_ssh); the rest waits.
    Ssh,
    /// All of them.
    All,
}

impl AutoAllow {
    pub fn is_ask(&self) -> bool {
        *self == AutoAllow::Ask
    }

    pub fn word(self) -> &'static str {
        match self {
            AutoAllow::Ask => "ask",
            AutoAllow::Ssh => "ssh",
            AutoAllow::All => "all",
        }
    }

    pub fn parse(s: &str) -> Option<AutoAllow> {
        match s {
            "ask" => Some(AutoAllow::Ask),
            "ssh" => Some(AutoAllow::Ssh),
            "all" => Some(AutoAllow::All),
            _ => None,
        }
    }
}

impl Run {
    pub fn new(agent: &str, key: &str, dir: &str) -> Run {
        Run {
            agent: agent.to_string(),
            key: key.to_string(),
            dir: dir.to_string(),
            args: Vec::new(),
            auto_allow: AutoAllow::Ask,
            remote: RemoteSet::default(),
            conversation: None,
            title: None,
        }
    }

    /// What kind of agent it is: "claude" for "claude" and "claude.work".
    pub fn kind(&self) -> &str {
        crate::agents::kind(&self.agent)
    }

    /// Where it runs: its work folder.
    pub fn workdir(&self) -> std::path::PathBuf {
        crate::paths::space_home(&self.key).join(&self.dir)
    }

    pub fn home(&self) -> std::path::PathBuf {
        crate::paths::space_home(&self.key)
    }

    pub fn user(&self) -> String {
        crate::paths::unix_user(&self.key)
    }
}

/// A secret of a space's: everything but its value.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SecretMeta {
    pub name: String,
    /// The machines it is put on.
    #[serde(default)]
    pub hosts: Vec<String>,
    /// A systemd unit to restart when it changes (the machine's, or the
    /// space's user's).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub restart: String,
    /// Where to make a new one (the service's key page).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// Remind to replace it after this many days (0: never).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub remind_days: u32,
    pub version: u32,
    /// When this version was set.
    pub set_at: u64,
    /// The version each machine has.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub delivered: BTreeMap<String, u32>,
    /// The value before is still looked for (and kept) until then.
    #[serde(default, skip_serializing_if = "is_zero64")]
    pub previous_until: u64,
    /// Where it was last seen in the open, and when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaked: Option<Leak>,
    /// When a reminder to replace it was sent.
    #[serde(default, skip_serializing_if = "is_zero64")]
    pub reminded: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Leak {
    pub at: u64,
    /// "chat 0199a2c4 of space shop", say.
    pub place: String,
}

fn is_zero64(n: &u64) -> bool {
    *n == 0
}

/// A machine a space works on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    pub host: String,
    /// Its usual login there: read-only or user.
    pub access: Access,
    /// Root there, for a time or until taken back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<Root>,
    /// Names the key of its user login there (spaces/<key>.<id>); empty:
    /// the space's key of before v0.16 (spaces/<key>), kept for the machine
    /// it had then. Each machine has a key of its own, so the space's agent
    /// holds a user key only for the machines it may log in to as a user.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_id: String,
}

impl Machine {
    pub fn new(host: &str, access: Access) -> Machine {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).expect("random bytes");
        Machine {
            host: host.to_string(),
            access,
            root: None,
            key_id: b.iter().map(|x| format!("{x:02x}")).collect(),
        }
    }

    /// How far it goes there now.
    pub fn tier(&self, now: u64) -> Tier {
        match &self.root {
            Some(r) if r.active(now) && r.ask => Tier::User,
            Some(r) if r.active(now) => Tier::Root,
            _ => self.access.tier(),
        }
    }

    /// Asks for each root command there now (root on approval).
    pub fn asks(&self, now: u64) -> bool {
        self.root.as_ref().is_some_and(|r| r.active(now) && r.ask)
    }

    /// Holds root there now, in any form (root on approval too).
    pub fn rooted(&self, now: u64) -> bool {
        self.root.as_ref().is_some_and(|r| r.active(now))
    }

    /// The key of its user login there.
    pub fn user_key(&self, space_key: &str) -> std::path::PathBuf {
        crate::paths::space_key_file(space_key, &self.key_id)
    }
}

impl Space {
    /// A new space's start: no machines yet, and its first agent (whose
    /// key is the space's).
    pub fn new(key: &str, agent: &str, rc_name: &str, created: u64) -> Space {
        Space {
            key: key.to_string(),
            machines: Vec::new(),
            agents: vec![Run::new(agent, key, rc_name)],
            mode: Mode::Server,
            remote_control: true,
            share_chats: false,
            mail: false,
            old_codex_remote: false,
            old_antigravity_remote: false,
            old_antigravity_name: None,
            rc_name: rc_name.to_string(),
            conversation: String::new(),
            created,
            old_agent: None,
            old_dir: None,
            old_args: None,
            old_host: None,
            old_access: None,
            old_root: None,
            until: None,
            title: None,
            owner: None,
            shares: BTreeMap::new(),
            secrets: Vec::new(),
        }
    }

    /// Its agent of this name; a kind's name ("claude") also finds the
    /// first of the kind, where none has just that name ("claude.work").
    pub fn run(&self, agent: &str) -> Option<&Run> {
        self.agents
            .iter()
            .find(|r| r.agent == agent)
            .or_else(|| self.agents.iter().find(|r| r.kind() == agent))
    }

    pub fn run_mut(&mut self, agent: &str) -> Option<&mut Run> {
        let key = self.run(agent)?.key.clone();
        self.agents.iter_mut().find(|r| r.key == key)
    }

    /// Its agents of a kind, in the order they were added.
    pub fn of_kind<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Run> + 'a {
        self.agents.iter().filter(move |r| r.kind() == kind)
    }

    /// The conversation a Claude of its resumes (single mode, or without
    /// Remote Control), and the name a new one gets.
    pub fn conversation_of<'a>(&'a self, r: &'a Run) -> &'a str {
        r.conversation.as_deref().unwrap_or(&self.conversation)
    }

    pub fn title_of<'a>(&'a self, r: &'a Run) -> Option<&'a str> {
        match &r.conversation {
            Some(_) => r.title.as_deref(),
            None => self.title.as_deref(),
        }
    }

    /// The name of another agent for the space: the kind's own
    /// ("claude") for its first of the kind, `KIND.ACCOUNT` for one
    /// named, which a second of a kind must be.
    pub fn free_agent_name(&self, kind: &str, account: Option<&str>) -> Result<String> {
        let taken = |n: &str| self.agents.iter().any(|r| r.agent == n);
        match account.map(str::trim).filter(|a| !a.is_empty()) {
            Some(a) => {
                if !crate::agents::account_ok(a) {
                    bail!(
                        "an agent's own name is 1 to 20 letters, digits, - or _, starting with a letter or digit: {a:?}"
                    );
                }
                let n = format!("{kind}{}{a}", crate::agents::ACCOUNT_SEP);
                if taken(&n) {
                    bail!("this space has {n} already");
                }
                Ok(n)
            }
            None if self.of_kind(kind).next().is_none() => Ok(kind.to_string()),
            None => bail!(
                "this space runs {kind} already; for another one, signed in to another account, give it a \
                 name (thorn agent add SPACE {kind} --as NAME)"
            ),
        }
    }

    /// Its agent by the key of its Unix user.
    pub fn run_by_key(&self, key: &str) -> Option<&Run> {
        self.agents.iter().find(|r| r.key == key)
    }

    /// The agent asked for, or its only one (also the first, for
    /// commands that need one: the terminal, say).
    pub fn pick(&self, agent: Option<&str>) -> Result<&Run> {
        match agent.filter(|a| !a.is_empty()) {
            Some(a) => match self.run(a) {
                Some(r) => Ok(r),
                None => bail!(
                    "this space runs no {a} (its agents: {})",
                    self.agents_text()
                ),
            },
            None => match self.agents.first() {
                Some(r) => Ok(r),
                None => bail!("this space runs no agent"),
            },
        }
    }

    /// Runs this kind of agent.
    pub fn has(&self, agent: &str) -> bool {
        self.run(agent).is_some()
    }

    /// "claude", "claude and codex".
    pub fn agents_text(&self) -> String {
        and_list(
            &self
                .agents
                .iter()
                .map(|r| r.agent.as_str())
                .collect::<Vec<_>>(),
        )
    }

    pub fn machine(&self, host: &str) -> Option<&Machine> {
        self.machines.iter().find(|m| m.host == host)
    }

    pub fn machine_mut(&mut self, host: &str) -> Option<&mut Machine> {
        self.machines.iter_mut().find(|m| m.host == host)
    }

    /// Works on this machine.
    pub fn on(&self, host: &str) -> bool {
        self.machine(host).is_some()
    }

    /// Its machines' names, in order.
    pub fn hosts(&self) -> Vec<&str> {
        self.machines.iter().map(|m| m.host.as_str()).collect()
    }

    /// "fig", "fig and nas", "fig, nas and pine".
    pub fn hosts_text(&self) -> String {
        and_list(&self.hosts())
    }

    /// How far `user` may go with this space (`admin`: a hub admin).
    pub fn level(&self, user: &str, admin: bool) -> Option<Level> {
        if admin || self.owner.as_deref() == Some(user) {
            return Some(Level::Owner);
        }
        self.shares.get(user).copied()
    }
}

/// "a", "a and b", "a, b and c".
pub fn and_list(v: &[&str]) -> String {
    match v {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Server,
    Single,
}

impl Block {
    pub fn active(&self, now: u64) -> bool {
        self.until.map_or(true, |u| now < u)
    }
}

impl Host {
    pub fn blocked(&self, now: u64) -> bool {
        self.block.as_ref().is_some_and(|b| b.active(now))
    }

    /// Space `key` still logs in as before the machine was set up: its
    /// own logins there are waiting to be made (see Pending::Accounts).
    pub fn keeps_old_login(&self, key: &str) -> bool {
        self.pending
            .iter()
            .any(|p| matches!(p, Pending::Accounts { key: k, keep: true, .. } if k == key))
    }

    /// Blackthorn logs in as root (directly; not through sudo).
    pub fn root_login(&self) -> bool {
        self.user == "root"
    }

    /// The logins its spaces can have.
    pub fn tiers(&self) -> Vec<Tier> {
        if self.setup.is_some() {
            return vec![Tier::ReadOnly, Tier::User, Tier::Root];
        }
        let mut v = Vec::new();
        if self.readonly.is_some() {
            v.push(Tier::ReadOnly);
        }
        v.push(if self.root_login() {
            Tier::Root
        } else {
            Tier::User
        });
        v
    }

    /// Root on approval: each root command waits for a yes (blackthorn-ask,
    /// put there by `thorn host setup`).
    pub fn can_ask(&self) -> bool {
        self.setup.is_some() && self.setup_version >= crate::logins::SETUP_VERSION
    }

    /// Why a space cannot have this on the machine (called `name`), in
    /// words that say what would make it possible; None when it can.
    pub fn why_not(&self, name: &str, want: Want) -> Option<String> {
        let ok = match want {
            Want::Login(Tier::Root) | Want::Root => self.tiers().contains(&Tier::Root),
            // Reached only as root, not set up: its spaces have root, which
            // goes back to nothing less (the state gives it).
            Want::Login(Tier::User) if self.setup.is_none() && self.root_login() => true,
            Want::Login(t) => self.tiers().contains(&t),
            Want::Ask => self.can_ask(),
        };
        if ok {
            return None;
        }
        let what = match want {
            Want::Login(Tier::ReadOnly) => "a read-only login",
            Want::Login(Tier::User) => "a user login of its own",
            Want::Login(Tier::Root) | Want::Root => "root",
            Want::Ask => "root on approval",
        };
        Some(if self.os != Os::Linux && self.setup.is_none() {
            format!(
                "{name} runs {}: its spaces log in as {}, the login blackthorn was given, with all it may do; \
                 {what} is for Linux machines",
                self.os.short(),
                self.user
            )
        } else if self.setup.is_none() && matches!(want, Want::Login(Tier::Root) | Want::Root) {
            format!(
                "blackthorn reaches {name} as {}, not root, so it has no root to give; to give root, \
                 reach it as root (or a user with sudo without a password) and set it up \
                 (Set up on its page, or thorn host setup {name})",
                self.user
            )
        } else if self.setup.is_none() {
            format!(
                "{name} is not set up for logins of each space's own yet, so a space cannot have {what} \
                 there: set it up first (Set up on its page, or thorn host setup {name})"
            )
        } else {
            format!(
                "{what} needs {name} set up again by this version of blackthorn \
                 (Set up on its page, or thorn host setup {name})"
            )
        })
    }
}

impl Host {
    /// What its spaces cannot have there, in one sentence for a form;
    /// None when it offers everything.
    pub fn limits(&self, name: &str) -> Option<String> {
        if self.os != Os::Linux && self.setup.is_none() {
            Some(format!(
                "{name} runs {}: its spaces log in as {}, the login blackthorn was given, with all it may do. \
                 Read-only logins, root for a time and root on approval are for Linux machines.",
                self.os.short(),
                self.user
            ))
        } else if self.setup.is_none() && !self.root_login() {
            Some(format!(
                "blackthorn reaches {name} as {}, not root: its spaces log in as {} and get no root. Setting it \
                 up (on its page; it needs root or sudo without a password there) gives each space logins of \
                 its own, and root.",
                self.user, self.user
            ))
        } else if self.setup.is_none() {
            Some(format!(
                "{name} is not set up for logins of each space's own: its spaces log in as root. Set it up on \
                 its page for read-only and user logins, root for a time and root on approval."
            ))
        } else if !self.can_ask() {
            Some(format!(
                "Root on approval needs {name} set up again by this version of blackthorn (on its page)."
            ))
        } else {
            None
        }
    }
}

/// What a space may be given on a machine (see `Host::why_not`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    Login(Tier),
    Root,
    Ask,
}

impl State {
    pub fn load(path: &Path) -> Result<State> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut st: State =
                    toml::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
                st.upgrade();
                Ok(st)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Brings a state written by an older version up to date:
    ///
    /// - v0.7 to v0.11 admin spaces become a usual login and root: a
    ///   time-limited one (its machine had a read-only login) stays
    ///   read-only, with root for the time it had left; any other keeps root
    ///   until taken back, over a user login. Where the admin login is not
    ///   root, it was a user's all along.
    /// - Before v0.16 a space had one machine: it becomes its only one,
    ///   keeping its key. Bridges (v0.2 to v0.15) are gone.
    /// - Before v0.20 a space ran one agent: it becomes its only one,
    ///   keeping the space's key (its home, units and chats stay).
    pub fn upgrade(&mut self) {
        self.old_bridges.clear();
        for s in self.spaces.values_mut() {
            // Before v0.20: one agent, under the space's key.
            if let Some(agent) = s.old_agent.take() {
                if s.agents.is_empty() {
                    let mut r = Run::new(&agent, &s.key, s.old_dir.as_deref().unwrap_or("work"));
                    r.args = s.old_args.take().unwrap_or_default();
                    s.agents.push(r);
                }
            }
            s.old_dir = None;
            s.old_args = None;
            // Before v0.37: the apps' reach, said by the space.
            let on = [
                (
                    crate::agents::CODEX,
                    std::mem::take(&mut s.old_codex_remote),
                ),
                (
                    crate::agents::ANTIGRAVITY,
                    std::mem::take(&mut s.old_antigravity_remote),
                ),
            ];
            for (agent, on) in on {
                if let Some(r) = s.run_mut(agent).filter(|_| on) {
                    r.remote.on = true;
                }
            }
            if let Some(name) = s.old_antigravity_name.take() {
                if let Some(r) = s.run_mut(crate::agents::ANTIGRAVITY) {
                    r.remote.name = Some(name);
                }
            }
        }
        for s in self.spaces.values_mut() {
            let Some(host) = s.old_host.take() else {
                continue;
            };
            let mut access = s.old_access.take().unwrap_or(Access::Admin);
            let mut root = s.old_root.take();
            if access == Access::Admin {
                let h = self.hosts.get(&host);
                let ro = h.is_some_and(|h| h.readonly.is_some());
                let root_login = h.is_some_and(|h| h.root_login());
                if ro {
                    access = Access::Readonly;
                    if let Some(u) = s.until {
                        root = Some(Root {
                            since: s.created,
                            until: Some(u),
                            ask: false,
                        });
                    }
                } else {
                    access = Access::User;
                    if root_login {
                        root = Some(Root {
                            since: s.created,
                            until: None,
                            ask: false,
                        });
                    }
                }
            }
            s.until = None;
            if !s.on(&host) {
                s.machines.insert(
                    0,
                    Machine {
                        host,
                        access,
                        root,
                        key_id: String::new(),
                    },
                );
            }
        }
    }

    /// Atomic replace: write a temporary file next to it, then rename.
    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self)?;
        let tmp = path.with_extension("toml.tmp");
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .with_context(|| format!("writing {}", tmp.display()))?;
            f.write_all(b"# Managed by thorn. Do not edit by hand; use the thorn command.\n")?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    }

    /// The hosts a space may reach right now: its machines, minus blocked
    /// ones.
    pub fn reachable_hosts<'a>(&'a self, space: &str, now: u64) -> Vec<(&'a str, &'a Host)> {
        let Some(s) = self.spaces.get(space) else {
            return Vec::new();
        };
        s.machines
            .iter()
            .filter_map(|m| self.hosts.get_key_value(&m.host))
            .filter(|(_, h)| !h.blocked(now))
            .map(|(n, h)| (n.as_str(), h))
            .collect()
    }

    /// How space `space` logs in to each machine it may reach now.
    ///
    /// A machine set up for it: its own logins there, `bt-<key>` (user, or
    /// root through sudo; with the machine's own key) or `bt-<key>-ro`, by
    /// how far it goes there now. None until they are made, except for a
    /// space that was at work there when the machine was set up: it keeps
    /// the login it had until then (see Pending::Accounts).
    ///
    /// Any other machine: the machine's own logins, its shared read-only
    /// one or blackthorn's (root, or a user's). Nothing if the login it
    /// should have is not there (a user login on a machine blackthorn
    /// reaches only as root, which has none).
    pub fn logins<'a>(&'a self, space: &str, now: u64) -> Vec<Login<'a>> {
        let Some(s) = self.spaces.get(space) else {
            return Vec::new();
        };
        self.reachable_hosts(space, now)
            .into_iter()
            .filter_map(|(name, h)| {
                let m = s.machine(name)?;
                let want = m.tier(now);
                if let Some(a) = h.setup.and(h.accounts.get(&s.key)) {
                    let tier = if a.full { want } else { Tier::ReadOnly };
                    let (user, key) = if tier == Tier::ReadOnly {
                        (
                            crate::paths::remote_ro_user(&s.key),
                            crate::paths::space_ro_key_file(&s.key),
                        )
                    } else {
                        (crate::paths::unix_user(&s.key), m.user_key(&s.key))
                    };
                    // With certificates: the one key in memory, whose
                    // certificate names this login.
                    let key = if h.ca && a.ca {
                        crate::ca::space_key(&s.key)
                    } else {
                        key
                    };
                    return Some(Login {
                        host: name,
                        h,
                        user,
                        key,
                        tier,
                    });
                }
                // Set up, and its own logins not made yet: none, unless it
                // keeps the one it had until they are.
                if h.setup.is_some() && !h.keeps_old_login(&s.key) {
                    return None;
                }
                let ro = h.readonly.as_ref().filter(|_| want == Tier::ReadOnly);
                if let Some(u) = ro {
                    return Some(Login {
                        host: name,
                        h,
                        user: u.clone(),
                        key: crate::paths::ro_key_file(name),
                        tier: Tier::ReadOnly,
                    });
                }
                let tier = if h.root_login() {
                    Tier::Root
                } else {
                    Tier::User
                };
                // A space gets no more than its tier.
                if tier > want {
                    return None;
                }
                Some(Login {
                    host: name,
                    h,
                    user: h.user.clone(),
                    key: crate::paths::key_file(name),
                    tier,
                })
            })
            .collect()
    }

    /// A space's machines it has no login on right now, and why.
    pub fn unavailable<'a>(&'a self, space: &str, now: u64) -> Vec<(&'a str, Unavailable)> {
        let Some(s) = self.spaces.get(space) else {
            return Vec::new();
        };
        let have: Vec<&'a str> = self
            .logins(space, now)
            .into_iter()
            .map(|l| l.host)
            .collect();
        s.machines
            .iter()
            .filter_map(|m| {
                let (name, h) = self.hosts.get_key_value(&m.host)?;
                if have.contains(&name.as_str()) {
                    return None;
                }
                let why = if h.blocked(now) {
                    Unavailable::Blocked
                } else if h.setup.is_some() && !h.accounts.contains_key(&s.key) {
                    Unavailable::NotReady
                } else {
                    Unavailable::NoLogin
                };
                Some((name.as_str(), why))
            })
            .collect()
    }

    /// The space other than `except` that holds root on `host` now (root
    /// on approval too): one at a time on a machine.
    pub fn root_holder(&self, host: &str, except: &str, now: u64) -> Option<&str> {
        self.spaces
            .iter()
            .filter(|(n, _)| n.as_str() != except)
            .find(|(_, s)| s.machine(host).is_some_and(|m| m.rooted(now)))
            .map(|(n, _)| n.as_str())
    }

    /// Lifts blocks whose time is up. Returns the hosts that were unblocked.
    pub fn expire_blocks(&mut self, now: u64) -> Vec<String> {
        let mut lifted = Vec::new();
        for (name, host) in self.hosts.iter_mut() {
            if host.block.as_ref().is_some_and(|b| !b.active(now)) {
                host.block = None;
                lifted.push(name.clone());
            }
        }
        lifted
    }

    pub fn space_by_key(&self, key: &str) -> Option<(&str, &Space)> {
        self.spaces
            .iter()
            .find(|(_, s)| s.key == key)
            .map(|(n, s)| (n.as_str(), s))
    }

    /// The space and agent whose Unix user has this key.
    pub fn run_by_key(&self, key: &str) -> Option<(&str, &Space, &Run)> {
        self.spaces
            .iter()
            .find_map(|(n, s)| s.run_by_key(key).map(|r| (n.as_str(), s, r)))
    }

    /// Every agent of every space.
    pub fn runs(&self) -> impl Iterator<Item = (&str, &Space, &Run)> {
        self.spaces
            .iter()
            .flat_map(|(n, s)| s.agents.iter().map(move |r| (n.as_str(), s, r)))
    }

    pub fn space(&self, name: &str) -> Result<&Space> {
        match self.spaces.get(name) {
            Some(s) => Ok(s),
            None => bail!("no space named {name:?} (thorn ls lists them)"),
        }
    }

    pub fn host(&self, name: &str) -> Result<&Host> {
        match self.hosts.get(name) {
            Some(h) => Ok(h),
            None => bail!("no host named {name:?} (thorn host ls lists them)"),
        }
    }

    /// The spaces working on a machine.
    pub fn spaces_on(&self, host: &str) -> Vec<&str> {
        self.spaces
            .iter()
            .filter(|(_, s)| s.on(host))
            .map(|(n, _)| n.as_str())
            .collect()
    }
}

/// Held for the whole of a command that changes state.
pub struct StateLock {
    _file: File,
}

impl StateLock {
    pub fn acquire(path: &Path) -> Result<StateLock> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        // SAFETY: flock on a file descriptor we own.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error()).context("locking blackthorn state");
        }
        Ok(StateLock { _file: file })
    }
}

/// Space and host names: they appear in commands, file names, ssh aliases
/// and Remote Control names, so keep them plain.
pub fn validate_name(kind: &str, name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        bail!(
            "{kind} name {name:?} is not allowed: use 1-32 characters, lowercase letters, \
             digits and '-', starting with a letter"
        );
    }
    Ok(())
}

/// Remote Control names are shown to you and passed to claude as one argument.
pub fn validate_rc_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    if !ok {
        bail!("Remote Control name {name:?} is not allowed: use letters, digits, '-', '_' and '.' (not first)");
    }
    Ok(())
}

/// Login names on the remote host.
pub fn validate_remote_user(user: &str) -> Result<()> {
    let ok = !user.is_empty()
        && user.len() <= 32
        && !user.starts_with('-')
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    if !ok {
        bail!("remote user {user:?} is not a valid login name");
    }
    Ok(())
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A space for tests elsewhere.
#[cfg(test)]
pub fn tests_space(host: &str) -> Space {
    tests::space(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(block: Option<Block>) -> Host {
        Host {
            address: "100.72.0.3".parse().unwrap(),
            port: 22,
            user: "frakw".into(),
            host_keys: vec![],
            os: Os::Linux,
            block,
            readonly: None,
            setup: None,
            setup_version: 0,
            rootless_docker: false,
            accounts: BTreeMap::new(),
            pending: Vec::new(),
            problem: None,
            ca: false,
            ca_problem: None,
            key_dropped: false,
            open_from: false,
        }
    }

    #[test]
    fn says_what_a_machine_cannot_give_and_why() {
        // Windows, reached as its user: that user, nothing else.
        let win = Host {
            os: Os::Windows,
            ..host(None)
        };
        assert_eq!(win.why_not("pc", Want::Login(Tier::User)), None);
        let why = win.why_not("pc", Want::Root).unwrap();
        assert!(
            why.contains("pc runs Windows") && why.contains("for Linux machines"),
            "{why}"
        );
        assert!(win.why_not("pc", Want::Login(Tier::ReadOnly)).is_some());
        assert!(win.why_not("pc", Want::Ask).is_some());
        assert!(win.limits("pc").unwrap().contains("runs Windows"));

        // Linux reached as a user, not set up: no root, told how to get it.
        let lin = host(None);
        let why = lin.why_not("box", Want::Root).unwrap();
        assert!(
            why.contains("not root") && why.contains("set it up"),
            "{why}"
        );
        assert!(lin
            .why_not("box", Want::Login(Tier::ReadOnly))
            .unwrap()
            .contains("not set up"));

        // Reached as root, not set up: root, and "user" (which is root).
        let rooted = Host {
            user: "root".into(),
            ..host(None)
        };
        assert_eq!(rooted.why_not("r", Want::Root), None);
        assert_eq!(rooted.why_not("r", Want::Login(Tier::User)), None);
        assert!(rooted.why_not("r", Want::Ask).is_some());

        // Set up, by an older blackthorn: everything but root on approval.
        let old = Host {
            setup: Some(1),
            setup_version: 1,
            ..host(None)
        };
        assert_eq!(old.why_not("o", Want::Login(Tier::ReadOnly)), None);
        assert_eq!(old.why_not("o", Want::Root), None);
        assert!(old
            .why_not("o", Want::Ask)
            .unwrap()
            .contains("set up again"));
        let new = Host {
            setup_version: crate::logins::SETUP_VERSION,
            ..old
        };
        assert_eq!(new.why_not("o", Want::Ask), None);
        assert_eq!(new.limits("o"), None);
    }

    pub fn space(host: &str) -> Space {
        let mut s = Space::new(&format!("k{host}"), "claude", &format!("{host}-claude"), 0);
        s.conversation = "7bb9dc88-2ec5-4933-90b6-b872466876b2".into();
        s.machines.push(Machine {
            host: host.into(),
            access: Access::User,
            root: None,
            key_id: String::new(),
        });
        s
    }

    fn forever() -> Option<Block> {
        Some(Block {
            since: 0,
            until: None,
            reason: None,
        })
    }

    #[test]
    fn names() {
        assert!(validate_name("space", "ops").is_ok());
        assert!(validate_name("space", "fig-2").is_ok());
        assert!(validate_name("space", "").is_err());
        assert!(validate_name("space", "1ops").is_err());
        assert!(validate_name("space", "Ops").is_err());
        assert!(validate_name("space", "a/b").is_err());
        assert!(validate_name("space", "-x").is_err());
        assert!(validate_name("space", &"a".repeat(33)).is_err());
        assert!(validate_rc_name("ops-hub").is_ok());
        assert!(validate_rc_name("ops hub").is_err());
        assert!(validate_remote_user("frakw").is_ok());
        assert!(validate_remote_user("-oProxyCommand=x").is_err());
        assert_eq!(and_list(&["a", "b", "c"]), "a, b and c");
        assert_eq!(and_list(&["a"]), "a");
    }

    #[test]
    fn blocks_and_expiry() {
        let timed = Block {
            since: 10,
            until: Some(100),
            reason: None,
        };
        assert!(forever().unwrap().active(1_000_000));
        assert!(timed.active(99));
        assert!(!timed.active(100));

        let mut st = State::default();
        st.hosts.insert("basil".into(), host(Some(timed)));
        st.hosts.insert("pine".into(), host(forever()));
        st.hosts.insert("nas".into(), host(None));
        assert!(st.expire_blocks(50).is_empty());
        assert_eq!(st.expire_blocks(100), vec!["basil".to_string()]);
        assert!(st.hosts["basil"].block.is_none());
        assert!(st.hosts["pine"].block.is_some());
    }

    #[test]
    fn a_space_reaches_its_machines() {
        let mut st = State::default();
        st.hosts.insert("fig".into(), host(None));
        st.hosts.insert("nas".into(), host(None));
        st.hosts.insert("pine".into(), host(forever()));
        let mut s = space("fig");
        s.machines.push(Machine::new("nas", Access::Readonly));
        s.machines.push(Machine::new("pine", Access::User));
        st.spaces.insert("ops".into(), s);
        st.spaces.insert("nas-claude".into(), space("nas"));
        let names = |st: &State, s: &str| -> Vec<String> {
            st.reachable_hosts(s, 5)
                .into_iter()
                .map(|(n, _)| n.to_string())
                .collect()
        };
        assert_eq!(names(&st, "ops"), vec!["fig", "nas"], "pine is blocked");
        assert_eq!(names(&st, "nas-claude"), vec!["nas"]);
        assert!(names(&st, "gone").is_empty());
        assert_eq!(st.spaces_on("nas"), vec!["nas-claude", "ops"]);
        assert_eq!(st.spaces["ops"].hosts_text(), "fig, nas and pine");
    }

    #[test]
    fn logins_follow_each_machines_access() {
        // Machines not set up: their own logins.
        let mut st = State::default();
        st.hosts.insert("fig".into(), host(None));
        let mut nas = host(None);
        nas.readonly = Some("blackthorn".into());
        st.hosts.insert("nas".into(), nas);
        let mut s = space("fig");
        s.machines.push(Machine::new("nas", Access::Readonly));
        st.spaces.insert("ops".into(), s);
        let l = st.logins("ops", 5);
        assert_eq!(l.len(), 2);
        assert_eq!(
            (l[0].host, l[0].user.as_str(), l[0].tier),
            ("fig", "frakw", Tier::User)
        );
        assert_eq!(
            (l[1].host, l[1].user.as_str(), l[1].tier),
            ("nas", "blackthorn", Tier::ReadOnly)
        );
        st.hosts.get_mut("nas").unwrap().readonly = None;
        assert_eq!(
            st.logins("ops", 5).len(),
            1,
            "no read-only login left on nas"
        );

        // Reached as root only: no user login there, root for root.
        st.hosts.get_mut("fig").unwrap().user = "root".into();
        assert!(st.logins("ops", 5).is_empty());
        st.spaces.get_mut("ops").unwrap().machines[0].root = Some(Root {
            since: 0,
            until: Some(10),
            ask: false,
        });
        let l = st.logins("ops", 5);
        assert_eq!((l[0].user.as_str(), l[0].tier), ("root", Tier::Root));
        assert!(st.logins("ops", 10).is_empty(), "root ran out");
    }

    #[test]
    fn logins_of_their_own() {
        let mut st = State::default();
        let mut fig = host(None);
        fig.setup = Some(1);
        st.hosts.insert("fig".into(), fig);
        let mut nas = host(None);
        nas.setup = Some(1);
        st.hosts.insert("nas".into(), nas);
        let mut s = space("fig");
        s.key = "a1b2c3d4".into();
        let mut m = Machine::new("nas", Access::Readonly);
        m.key_id = "0f0f0f0f".into();
        s.machines.push(m);
        st.spaces.insert("ops".into(), s);
        assert!(st.logins("ops", 5).is_empty(), "not made yet");
        for h in ["fig", "nas"] {
            st.hosts.get_mut(h).unwrap().accounts.insert(
                "a1b2c3d4".into(),
                Account {
                    full: true,
                    srv: Some("ops".into()),
                    ca: false,
                },
            );
        }
        let l = st.logins("ops", 5);
        assert_eq!((l[0].user.as_str(), l[0].tier), ("bt-a1b2c3d4", Tier::User));
        assert!(l[0].key.ends_with("spaces/a1b2c3d4"), "the key of before");
        assert_eq!(
            (l[1].user.as_str(), l[1].tier),
            ("bt-a1b2c3d4-ro", Tier::ReadOnly)
        );
        assert!(l[1].key.ends_with("spaces/a1b2c3d4-ro"));

        // Each machine its own: root on nas only.
        st.spaces.get_mut("ops").unwrap().machines[1].root = Some(Root {
            since: 0,
            until: None,
            ask: false,
        });
        let l = st.logins("ops", 5);
        assert_eq!(l[0].tier, Tier::User, "fig stays a user");
        assert_eq!(
            (l[1].user.as_str(), l[1].tier),
            ("bt-a1b2c3d4", Tier::Root),
            "root is the user login with sudo"
        );
        assert!(
            l[1].key.ends_with("spaces/a1b2c3d4.0f0f0f0f"),
            "with nas's own key"
        );
        assert_eq!(st.root_holder("nas", "other", 5), Some("ops"));
        assert_eq!(st.root_holder("nas", "ops", 5), None);
        assert_eq!(st.root_holder("fig", "other", 5), None);
    }

    #[test]
    fn a_setup_does_not_take_the_machine_away() {
        let mut st = State::default();
        let mut fig = host(None);
        fig.user = "root".into();
        st.hosts.insert("fig".into(), fig);
        let mut s = space("fig");
        s.key = "a1b2c3d4".into();
        s.machines[0].root = Some(Root {
            since: 0,
            until: None,
            ask: false,
        });
        st.spaces.insert("ops".into(), s);
        let before = st.logins("ops", 5);
        assert_eq!(
            (before[0].user.as_str(), before[0].tier),
            ("root", Tier::Root)
        );
        let before_key = before[0].key.clone();

        // Set up, with its logins on the way: the login of before stays.
        let fig = st.hosts.get_mut("fig").unwrap();
        fig.setup = Some(1);
        fig.pending.push(Pending::Accounts {
            key: "a1b2c3d4".into(),
            full: true,
            keep: true,
        });
        let l = st.logins("ops", 5);
        assert_eq!((l[0].user.as_str(), l[0].tier), ("root", Tier::Root));
        assert_eq!(l[0].key, before_key);
        assert!(st.unavailable("ops", 5).is_empty());

        // Without it (a space added later): none until made, and why.
        st.hosts.get_mut("fig").unwrap().pending.clear();
        assert!(st.logins("ops", 5).is_empty());
        assert_eq!(
            st.unavailable("ops", 5),
            vec![("fig", Unavailable::NotReady)]
        );
        st.hosts.get_mut("fig").unwrap().block = forever();
        assert_eq!(
            st.unavailable("ops", 5),
            vec![("fig", Unavailable::Blocked)]
        );

        // Made: its own, and nothing unavailable.
        let fig = st.hosts.get_mut("fig").unwrap();
        fig.block = None;
        fig.accounts.insert(
            "a1b2c3d4".into(),
            Account {
                full: true,
                srv: Some("ops".into()),
                ca: false,
            },
        );
        let l = st.logins("ops", 5);
        assert_eq!((l[0].user.as_str(), l[0].tier), ("bt-a1b2c3d4", Tier::Root));
        assert!(st.unavailable("ops", 5).is_empty());
    }

    #[test]
    fn spaces_of_before_get_their_machine() {
        let text = r#"
[hosts.fig]
address = "100.72.0.3"
port = 22
user = "root"

[hosts.nas]
address = "100.72.0.4"
port = 22
user = "root"
readonly = "blackthorn"

[hosts.mac]
address = "100.72.0.5"
port = 22
user = "frakw"

[spaces.fig-claude]
key = "k1"
host = "fig"
agent = "claude"
rc_name = "fig-claude"
conversation = "c"
created = 1
access = "user"
root = { since = 5, until = 900, ask = true }

[spaces.fig-admin]
key = "k2"
host = "fig"
agent = "claude"
rc_name = "fig-admin"
conversation = "c"
created = 1
access = "admin"

[spaces.nas-admin]
key = "k3"
host = "nas"
agent = "claude"
rc_name = "nas-admin"
conversation = "c"
created = 1
access = "admin"
until = 500

[spaces.mac-claude]
key = "k4"
host = "mac"
agent = "claude"
rc_name = "mac-claude"
conversation = "c"
created = 1

[[bridges]]
from = "fig-claude"
to = "nas-admin"
since = 1
"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.toml");
        std::fs::write(&path, text).unwrap();
        let st = State::load(&path).unwrap();
        let get = |n: &str| {
            let s = &st.spaces[n];
            assert_eq!(s.machines.len(), 1);
            let m = &s.machines[0];
            assert!(m.key_id.is_empty(), "keeps its key");
            (
                m.host.clone(),
                m.access,
                m.root.as_ref().map(|r| (r.until, r.ask)),
            )
        };
        assert_eq!(
            get("fig-claude"),
            ("fig".into(), Access::User, Some((Some(900), true)))
        );
        assert_eq!(
            get("fig-admin"),
            ("fig".into(), Access::User, Some((None, false)))
        );
        assert_eq!(
            get("nas-admin"),
            ("nas".into(), Access::Readonly, Some((Some(500), false)))
        );
        assert_eq!(
            get("mac-claude"),
            ("mac".into(), Access::User, None),
            "frakw is no root"
        );
        // One agent each, under the space's own key (home and chats stay).
        assert_eq!(
            st.spaces["fig-claude"].agents,
            vec![Run::new("claude", "k1", "work")]
        );
        st.save(&path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("bridges"), "bridges are gone");
        assert!(
            saved.contains("[[spaces.fig-claude.agents]]"),
            "the agent is in a table of its own: {saved}"
        );
        assert_eq!(State::load(&path).unwrap(), st);
    }

    #[test]
    fn spaces_of_several_agents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.toml");
        let mut st = State::default();
        let mut s = space("fig");
        let mut codex = Run::new("codex", "c0dec0de", "fig-claude");
        codex.args = vec!["-m".into(), "gpt-6".into()];
        s.agents.push(codex);
        st.spaces.insert("ops".into(), s);
        st.save(&path).unwrap();
        let back = State::load(&path).unwrap();
        assert_eq!(back, st);
        let s = &back.spaces["ops"];
        assert_eq!(s.agents_text(), "claude and codex");
        assert_eq!(s.pick(None).unwrap().agent, "claude");
        assert_eq!(s.pick(Some("codex")).unwrap().key, "c0dec0de");
        assert!(s.pick(Some("aider")).is_err());
        assert_eq!(
            back.run_by_key("c0dec0de")
                .map(|(n, _, r)| (n, r.agent.as_str())),
            Some(("ops", "codex"))
        );
        assert_eq!(back.runs().count(), 2);
        assert_eq!(
            s.run("codex").unwrap().workdir(),
            std::path::PathBuf::from("/var/lib/blackthorn/spaces/c0dec0de/fig-claude")
        );
    }

    #[test]
    fn the_apps_reach_moves_from_the_space_to_its_agents() {
        use crate::agents::{ANTIGRAVITY, CODEX};
        let mut st = State::default();
        let mut s = space("fig");
        s.agents.push(Run::new(CODEX, "k2", "w"));
        s.agents.push(Run::new(ANTIGRAVITY, "k3", "w"));
        st.spaces.insert("one".into(), s);
        let text = toml::to_string(&st).unwrap();
        // As v0.36 wrote it.
        let old = text.replacen(
            "[spaces.one]\n",
            "[spaces.one]\ncodex_remote = true\nantigravity_remote = true\nantigravity_name = \"agy one\"\n",
            1,
        );
        assert_ne!(old, text, "{text}");
        let mut back: State = toml::from_str(&old).unwrap();
        back.upgrade();
        let s = &back.spaces["one"];
        assert!(!s.agents[0].remote.on, "Claude's is the space's own");
        assert!(s.run(CODEX).unwrap().remote.on);
        let agy = &s.run(ANTIGRAVITY).unwrap().remote;
        assert!(agy.on);
        assert_eq!(agy.name.as_deref(), Some("agy one"));
        let new = toml::to_string(&back).unwrap();
        assert!(
            !new.contains("codex_remote") && !new.contains("antigravity_name"),
            "{new}"
        );
        let mut again: State = toml::from_str(&new).unwrap();
        again.upgrade();
        assert_eq!(again.spaces["one"].agents, s.agents);
        // One that never had them on has nothing written.
        assert!(
            !text.contains("[spaces.one.agents.remote]") && !text.contains("remote = {"),
            "{text}"
        );
    }

    #[test]
    fn pending_work_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.toml");
        let mut st = State::default();
        let mut h = host(None);
        h.setup = Some(3);
        h.pending = vec![
            Pending::Accounts {
                key: "a".into(),
                full: true,
                keep: true,
            },
            Pending::Revoke { key: "b".into() },
            Pending::Remove {
                key: "c".into(),
                srv: Some("x".into()),
                purge: true,
            },
        ];
        st.hosts.insert("fig".into(), h);
        st.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap(), st);
    }

    #[test]
    fn os_from_uname() {
        assert_eq!(Os::from_uname("Linux\n"), Some(Os::Linux));
        assert_eq!(Os::from_uname("Darwin"), Some(Os::Macos));
        assert_eq!(Os::from_uname("MINGW64_NT"), None);
        // As a Windows 10 LTSC machine answered, in cmd.exe.
        assert_eq!(
            Os::from_windows("Windows_NT\r\n", "$env:OS\r\n"),
            Some(Os::Windows)
        );
        assert_eq!(
            Os::from_windows("%OS%\r\n", "Windows_NT\r\n"),
            Some(Os::WindowsPowershell)
        );
        assert_eq!(Os::from_windows("%OS%\n", ":OS\n"), None, "a POSIX shell");
        assert!(Os::WindowsPowershell.windows() && !Os::Macos.windows());
    }

    #[test]
    fn save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.toml");
        let mut st = State::default();
        st.hosts.insert(
            "basil".into(),
            host(Some(Block {
                since: 1,
                until: Some(2),
                reason: Some("x".into()),
            })),
        );
        let mut s = space("basil");
        s.machines.push(Machine::new("nas", Access::Readonly));
        st.spaces.insert("basil-claude".into(), s);
        st.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap(), st);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn missing_state_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            State::load(&dir.path().join("none.toml")).unwrap(),
            State::default()
        );
    }

    #[test]
    fn an_agent_name_keeps_its_kind() {
        let r = Run::new("claude.a_b-1", "k", "d");
        assert_eq!(r.kind(), "claude");
    }

    #[test]
    fn several_agents_of_a_kind() {
        let mut s = Space::new("k1", "claude", "fig", 0);
        assert_eq!(s.free_agent_name("codex", None).unwrap(), "codex");
        s.agents.push(Run::new("codex", "k2", "fig"));
        // A second of a kind is named.
        let e = s.free_agent_name("codex", None).unwrap_err().to_string();
        assert!(
            e.contains("runs codex already") && e.contains("--as"),
            "{e}"
        );
        assert_eq!(
            s.free_agent_name("codex", Some("work")).unwrap(),
            "codex.work"
        );
        s.agents.push(Run::new("codex.work", "k3", "fig"));
        assert!(s.free_agent_name("codex", Some("work")).is_err());
        for bad in ["a.b", "-x", "", " ", "a b", "ä", "123456789012345678901"] {
            assert!(
                s.free_agent_name("codex", Some(bad)).is_err() || bad.trim().is_empty(),
                "{bad:?}"
            );
        }
        assert_eq!(s.run("codex").unwrap().key, "k2");
        assert_eq!(s.run("codex.work").unwrap().key, "k3");
        assert_eq!(s.run("codex.work").unwrap().kind(), "codex");
        assert_eq!(s.of_kind("codex").count(), 2);
        // The kind's name finds the first of the kind left.
        s.agents.retain(|r| r.agent != "codex");
        assert_eq!(s.run("codex").unwrap().key, "k3");
        assert_eq!(s.run_mut("codex").unwrap().key, "k3");
        assert!(s.has("codex") && !s.has("grok") && s.run("codex.x").is_none());
        // One of several Claudes resumes a conversation of its own.
        s.conversation = "c-1".into();
        s.title = Some("first".into());
        let mut b = Run::new("claude.b", "k4", "fig");
        b.conversation = Some("c-2".into());
        s.agents.push(b);
        assert_eq!(s.conversation_of(s.run("claude").unwrap()), "c-1");
        assert_eq!(s.title_of(s.run("claude").unwrap()), Some("first"));
        assert_eq!(s.conversation_of(s.run("claude.b").unwrap()), "c-2");
        assert_eq!(s.title_of(s.run("claude.b").unwrap()), None);
        // Written and read again as it is; an agent without them has no
        // such lines (an older thorn reads the file still).
        let text = toml::to_string(&s).unwrap();
        assert_eq!(text.matches("conversation = ").count(), 2, "{text}");
        assert_eq!(toml::from_str::<Space>(&text).unwrap(), s);
    }
}
