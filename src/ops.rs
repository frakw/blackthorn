//! Every operation blackthorn offers, independent of how it is asked for.
//! The CLI and the web API both call these functions, so they offer the same
//! things. Functions that change state open (and lock) the context
//! themselves and never print; they return what happened.

use crate::agents::{Drive, Remote, SignIn};
use crate::config::{Config, CLAUDE};
use crate::ctx::{self, Ctx};
use crate::state::{
    now, validate_name, validate_rc_name, Access, Block, Host, Level, Mode, Os, Run, Space, State,
    Tier, Want,
};
use crate::{acp_bridge, apply, keys, paths, render, sys, units};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

mod chats;
mod hosts;
mod install;
mod mail;
mod peers;
mod settings;
mod sign_in;
mod space;
mod tailscale;
mod tick;
mod update;
pub use chats::*;
pub use hosts::*;
pub use install::*;
pub use mail::*;
pub use peers::*;
pub use settings::*;
pub use sign_in::*;
pub use space::*;
pub use tailscale::*;
pub use tick::*;
pub use update::*;

// ---------------------------------------------------------------- views

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Overview {
    pub hub: HubView,
    pub spaces: Vec<SpaceView>,
    pub hosts: Vec<HostView>,
    pub agents: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubView {
    pub hostname: String,
    pub firewall_loaded: bool,
    pub timer: String,
    pub claude_version: Option<String>,
    pub https_anywhere: bool,
    pub admin_from: Vec<IpAddr>,
    pub denied_inbound: Vec<IpAddr>,
    pub web_listen: Vec<String>,
    pub memory_available_mb: Option<u64>,
    /// Whether the hub's own clock is kept right by NTP (None: not known).
    /// Codes from an authenticator app depend on it.
    #[serde(default)]
    pub clock_synced: Option<bool>,
    /// The networks the hub is on, for the map.
    #[serde(default)]
    pub net: NetView,
}

/// The hub's networks: its tailnet (and who coordinates it) and its LAN
/// (and the router that is its way to the internet).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NetView {
    /// The tailnet's coordination server: "Tailscale", or your headscale's
    /// host name. None: not on a tailnet.
    pub control: Option<String>,
    /// The hub's LAN, e.g. "192.168.10.0/24".
    pub lan: Option<String>,
    /// Its default gateway.
    pub router: Option<IpAddr>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceView {
    pub name: String,
    /// The machines it works on, and how it stands on each.
    pub machines: Vec<MachineView>,
    /// Its agents, in the order they were added.
    pub agents: Vec<AgentView>,
    pub mode: Mode,
    /// Claude: reachable through Remote Control.
    #[serde(default = "crate::render::yes")]
    pub remote_control: bool,
    /// Its agents may read each other's chats.
    #[serde(default)]
    pub share_chats: bool,
    /// Its agents have mailboxes.
    #[serde(default)]
    pub mail: bool,
    /// Codex: reachable from the Codex app.
    #[serde(default)]
    pub codex_remote: bool,
    /// Antigravity: reachable from the Antigravity app.
    #[serde(default)]
    pub antigravity_remote: bool,
    /// The name the Antigravity app lists it under.
    #[serde(default)]
    pub antigravity_name: String,
    /// Its agents whose chats are on the hub (Codex, those speaking ACP).
    #[serde(default)]
    pub bridged: Vec<String>,
    pub rc_name: String,
    /// Its agents together: "running" when each runs, else how the first
    /// that does not stands ("stopped", "failed", "needs login", ...).
    pub state: String,
    /// Its agents' memory together.
    pub memory_mb: Option<u64>,
    /// Hosts it can reach right now.
    pub reachable: Vec<String>,
    /// Some agent's extra arguments skip permission prompts (auto mode):
    /// risky with root.
    #[serde(default)]
    pub unattended: bool,
    /// Its owner (None: hub admins), and who else may do what with it.
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub shares: Vec<(String, Level)>,
    /// How far the account asking may go with it (set by the API).
    #[serde(default)]
    pub level: Option<Level>,
}

/// One agent of a space's.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentView {
    /// "claude", "codex", ...
    pub agent: String,
    /// "running", "stopped", "failed", "needs login", ...
    pub state: String,
    pub memory_mb: Option<u64>,
    /// Something of it still runs the thorn from before an update: it
    /// uses the new one once restarted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// Conversations written to in the last 24 hours (Claude only).
    #[serde(default)]
    pub chats_24h: Option<usize>,
    /// The model it last answered with ("Opus 5.5"), Claude only.
    #[serde(default)]
    pub model: Option<String>,
    /// Its work folder's name (what the Claude app calls its
    /// environment).
    #[serde(default)]
    pub dir: String,
    /// Its extra arguments skip permission prompts (or the bridge allows
    /// all it asks).
    #[serde(default)]
    pub unattended: bool,
    /// It works behind the hub's ACP bridge (Antigravity), and what of
    /// its permission requests the bridge allows by itself ("ask", "ssh",
    /// "all"; see state::AutoAllow).
    #[serde(default)]
    pub acp: bool,
    #[serde(default)]
    pub auto_allow: String,
    /// How it is signed in, and its maker's app that reaches its chats
    /// (see agents::AgentSpec).
    #[serde(default)]
    pub sign_in: SignIn,
    /// An API key signs it in (as well).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub takes_key: bool,
    #[serde(default)]
    pub remote: Option<crate::agents::Remote>,
}

impl AgentView {
    /// What kind of agent it is: "claude" for "claude" and "claude.work".
    pub fn kind(&self) -> &str {
        crate::agents::kind(&self.agent)
    }
}

impl SpaceView {
    /// Its agent of this name, or the first of the kind so named.
    pub fn agent(&self, agent: &str) -> Option<&AgentView> {
        self.agents
            .iter()
            .find(|a| a.agent == agent)
            .or_else(|| self.agents.iter().find(|a| a.kind() == agent))
    }

    /// Its agents of a kind.
    pub fn of_kind<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a AgentView> + 'a {
        self.agents.iter().filter(move |a| a.kind() == kind)
    }

    pub fn has(&self, agent: &str) -> bool {
        self.agent(agent).is_some()
    }

    /// Whether this agent of its has its chats on the hub.
    pub fn is_bridged(&self, agent: &str) -> bool {
        self.bridged.iter().any(|a| a == agent)
    }

    /// "claude", "claude and codex".
    pub fn agents_text(&self) -> String {
        let v: Vec<&str> = self.agents.iter().map(|a| a.agent.as_str()).collect();
        crate::state::and_list(&v)
    }

    pub fn machine(&self, host: &str) -> Option<&MachineView> {
        self.machines.iter().find(|m| m.host == host)
    }

    pub fn on(&self, host: &str) -> bool {
        self.machine(host).is_some()
    }

    /// "fig", "fig and nas".
    pub fn hosts_text(&self) -> String {
        let v: Vec<&str> = self.machines.iter().map(|m| m.host.as_str()).collect();
        crate::state::and_list(&v)
    }

    /// Has root (in any form) on some machine now.
    pub fn rooted(&self) -> bool {
        self.machines.iter().any(|m| m.root.is_some())
    }
}

/// How a space stands on one of its machines.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineView {
    pub host: String,
    /// Its usual login: read-only or user.
    pub access: Access,
    /// How far it goes there now (root while it has it).
    #[serde(default = "default_tier")]
    pub tier: Tier,
    /// It has root there: since, and until when (None: until taken back).
    #[serde(default)]
    pub root: Option<crate::state::Root>,
    /// The login it uses there now ("bt-9cf982e0", "root"); empty when it
    /// has none there.
    #[serde(default)]
    pub login: String,
    /// Its folder there (/srv/<name>), on a set-up machine.
    #[serde(default)]
    pub srv: Option<String>,
    /// It reaches the machine now (the machine answers, the firewall lets
    /// it through, it has a login there), and why (not), in words.
    #[serde(default)]
    pub linked: bool,
    #[serde(default)]
    pub link: String,
}

fn default_tier() -> Tier {
    Tier::User
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostView {
    pub name: String,
    pub address: IpAddr,
    pub port: u16,
    pub user: String,
    pub os: Os,
    pub spaces: Vec<String>,
    /// The shared read-only login of before v0.12, if it still has one.
    #[serde(default)]
    pub readonly: Option<String>,
    pub blocked: bool,
    /// "BLOCKED for 42m (kernel upgrade)" or "open".
    pub status: String,
    /// Set up for logins of each space's own, since.
    #[serde(default)]
    pub setup: Option<u64>,
    /// The logins its spaces can have.
    #[serde(default)]
    pub tiers: Vec<Tier>,
    #[serde(default)]
    pub rootless_docker: bool,
    /// Its spaces' logins there: (space, login, tier now).
    #[serde(default)]
    pub logins: Vec<(String, String, Tier)>,
    /// Changes it still needs, in words.
    #[serde(default)]
    pub pending: Vec<String>,
    /// Why setting it up failed last.
    #[serde(default)]
    pub problem: Option<String>,
    /// It takes blackthorn's certificates; or why not; and whether its
    /// management key line is gone.
    #[serde(default)]
    pub ca: bool,
    #[serde(default)]
    pub ca_problem: Option<String>,
    #[serde(default)]
    pub key_dropped: bool,
    /// Its key lines have no from="..." limit (Host::open_from).
    #[serde(default)]
    pub open_from: bool,
    /// Its clock is off: what to do about it.
    #[serde(default)]
    pub clock: Option<String>,
    /// It offers root on approval.
    #[serde(default)]
    pub ask: bool,
    /// What its spaces cannot have there, in a sentence.
    #[serde(default)]
    pub limits: Option<String>,
}

impl HostView {
    /// What went wrong when the hub last worked on the machine, without
    /// its name in front.
    pub fn trouble(&self) -> Option<&str> {
        let p = self.problem.as_deref().or(self.ca_problem.as_deref())?;
        Some(
            p.strip_prefix(self.name.as_str())
                .and_then(|r| r.strip_prefix(": "))
                .unwrap_or(p),
        )
    }
}

/// How a space stands, from its agents: the first thing wrong with one,
/// else running. An agent blackthorn no longer has says nothing of the
/// others (the space would show as down while they work).
fn space_state<'a>(agents: impl Iterator<Item = &'a str> + Clone) -> &'a str {
    let mut known = agents.clone().filter(|s| *s != "unsupported").peekable();
    if known.peek().is_none() {
        return agents.clone().next().unwrap_or("no agent");
    }
    known.find(|s| *s != "running").unwrap_or("running")
}

pub fn overview(with_version: bool) -> Result<Overview> {
    let (cfg, state) = ctx::read_only()?;
    let t = now();
    let unit_names: Vec<String> = state
        .spaces
        .values()
        .flat_map(|s| s.agents.iter().map(|r| paths::space_unit(&r.key)))
        .chain([units::TICK_TIMER.to_string()])
        .collect();
    // Each of these asks another program: all at once.
    let (unit_now, firewall_loaded, clock, net) = std::thread::scope(|on| {
        let units = on.spawn(|| sys::units_now(&unit_names));
        let firewall = on.spawn(|| crate::firewall::show().is_ok());
        let clock = on.spawn(clock_synced);
        let net = on.spawn(net_view);
        (
            units.join().unwrap_or_default(),
            firewall.join().unwrap_or_default(),
            clock.join().unwrap_or_default(),
            net.join().unwrap_or_default(),
        )
    });
    let state_of = |unit: &str| {
        unit_now
            .get(unit)
            .map_or_else(|| "unknown".to_string(), |(s, _)| s.clone())
    };
    let hub = HubView {
        hostname: sys::hostname(),
        firewall_loaded,
        timer: state_of(units::TICK_TIMER),
        claude_version: if with_version {
            claude_version(&cfg)
        } else {
            None
        },
        https_anywhere: cfg.egress.https_anywhere,
        admin_from: cfg.inbound.admin_from.clone(),
        denied_inbound: crate::apply::denied_inbound(&cfg, &state),
        web_listen: cfg.web.listen.iter().map(|a| a.to_string()).collect(),
        memory_available_mb: memory_available_mb(),
        clock_synced: clock,
        net,
    };
    let reaches = crate::reach::load();
    let replaced = sys::users_on_a_replaced_thorn();
    let spaces = state
        .spaces
        .iter()
        .map(|(name, s)| {
            let agents: Vec<AgentView> = s
                .agents
                .iter()
                .map(|r| {
                    let unit = paths::space_unit(&r.key);
                    let spec = cfg.spec(&r.agent);
                    AgentView {
                        agent: r.agent.clone(),
                        state: tick::agent_state_in(&cfg, r, || state_of(&unit)),
                        memory_mb: unit_now
                            .get(&unit)
                            .and_then(|(_, m)| *m)
                            .map(|b| b / 1_048_576),
                        stale: space_uid(&r.key).is_ok_and(|uid| replaced.contains(&uid)),
                        chats_24h: (r.kind() == CLAUDE).then(|| recent_chats(&r.key, t)),
                        model: (r.kind() == CLAUDE)
                            .then(|| last_model(&r.key))
                            .flatten()
                            .map(|m| model_name(&m)),
                        dir: r.dir.clone(),
                        unattended: unattended(&r.args)
                            || (r.kind() == CLAUDE && unattended(&cfg.claude_args))
                            || spec.as_ref().is_some_and(|a| a.free_hand)
                            || r.auto_allow == crate::state::AutoAllow::All,
                        acp: cfg.acp(&r.agent),
                        auto_allow: r.auto_allow.word().to_string(),
                        sign_in: spec.as_ref().map(|a| a.sign_in).unwrap_or_default(),
                        takes_key: spec.as_ref().is_some_and(|a| a.takes_key()),
                        remote: spec.as_ref().and_then(|a| a.remote),
                    }
                })
                .collect();
            let state_str = space_state(agents.iter().map(|a| a.state.as_str())).to_string();
            let memory = agents.iter().filter_map(|a| a.memory_mb).sum::<u64>();
            let memory_mb = agents
                .iter()
                .any(|a| a.memory_mb.is_some())
                .then_some(memory);
            let logins = state.logins(name, t);
            let machines = s
                .machines
                .iter()
                .map(|m| {
                    let login = logins
                        .iter()
                        .find(|l| l.host == m.host)
                        .map(|l| l.user.clone())
                        .unwrap_or_default();
                    let blocked = state
                        .hosts
                        .get(&m.host)
                        .and_then(|h| h.block.as_ref())
                        .filter(|b| b.active(t))
                        .map(|b| describe_block(b, t));
                    let (linked, link) =
                        crate::reach::link(reaches.get(&m.host), blocked.as_deref(), &login, t);
                    MachineView {
                        host: m.host.clone(),
                        access: m.access,
                        tier: m.tier(t),
                        root: m.root.clone().filter(|r| r.active(t)),
                        login,
                        srv: state
                            .hosts
                            .get(&m.host)
                            .and_then(|h| h.accounts.get(&s.key))
                            .and_then(|a| a.srv.clone()),
                        linked,
                        link,
                    }
                })
                .collect();
            // What the space's agent with this app has set for it.
            let reach = |app: Remote| {
                s.agents
                    .iter()
                    .find(|r| cfg.spec(&r.agent).is_some_and(|a| a.remote == Some(app)))
                    .map(|r| &r.remote)
            };
            SpaceView {
                name: name.clone(),
                machines,
                unattended: agents.iter().any(|a| a.unattended),
                agents,
                mode: s.mode,
                remote_control: s.remote_control,
                share_chats: s.share_chats,
                mail: s.mail,
                codex_remote: reach(Remote::Codex).is_some_and(|r| r.on),
                antigravity_remote: reach(Remote::Antigravity).is_some_and(|r| r.on),
                antigravity_name: reach(Remote::Antigravity)
                    .and_then(|r| r.name.clone())
                    .unwrap_or_else(|| s.rc_name.clone()),
                bridged: s
                    .agents
                    .iter()
                    .filter(|r| cfg.bridged(&r.agent))
                    .map(|r| r.agent.clone())
                    .collect(),
                rc_name: s.rc_name.clone(),
                state: state_str,
                memory_mb,
                reachable: state
                    .reachable_hosts(name, t)
                    .into_iter()
                    .map(|(n, _)| n.to_string())
                    .collect(),
                owner: s.owner.clone(),
                shares: s.shares.iter().map(|(a, l)| (a.clone(), *l)).collect(),
                level: None,
            }
        })
        .collect();
    let clocks = crate::clock::load();
    let hosts = state
        .hosts
        .iter()
        .map(|(name, h)| HostView {
            name: name.clone(),
            address: h.address,
            port: h.port,
            user: h.user.clone(),
            os: h.os,
            spaces: state
                .spaces_on(name)
                .into_iter()
                .map(String::from)
                .collect(),
            readonly: h.readonly.clone(),
            blocked: h.blocked(t),
            status: match &h.block {
                Some(b) if b.active(t) => describe_block(b, t),
                _ => "open".into(),
            },
            setup: h.setup,
            tiers: h.tiers(),
            rootless_docker: h.rootless_docker,
            logins: state
                .spaces
                .keys()
                .flat_map(|sn| {
                    state
                        .logins(sn, t)
                        .into_iter()
                        .filter(|l| l.host == name.as_str())
                        .map(|l| (sn.clone(), l.user, l.tier))
                        .collect::<Vec<_>>()
                })
                .collect(),
            pending: h
                .pending
                .iter()
                .map(|p| {
                    let space = state
                        .space_by_key(p.key())
                        .map(|(n, _)| n.to_string())
                        .unwrap_or_else(|| format!("a removed space ({})", p.key()));
                    match p {
                        crate::state::Pending::Accounts { .. } => {
                            format!("make the logins of {space}")
                        }
                        crate::state::Pending::Revoke { .. } => {
                            format!("take root back from {space}")
                        }
                        crate::state::Pending::Remove { .. } => {
                            format!("remove the logins of {space}")
                        }
                        crate::state::Pending::Trust => {
                            "send the certificate authorities to trust".to_string()
                        }
                        crate::state::Pending::Secret { name, .. } => {
                            format!("put the secret {name} of {space}")
                        }
                        crate::state::Pending::SecretRm { name, .. } => {
                            format!("remove the secret {name} of {space}")
                        }
                    }
                })
                .collect(),
            problem: h.problem.as_ref().map(|p| p.text.clone()),
            ca: h.ca,
            ca_problem: h.ca_problem.clone(),
            key_dropped: h.key_dropped,
            open_from: h.open_from,
            clock: crate::clock::problem(crate::clock::offset_in(&clocks, name, t)),
            ask: h.can_ask(),
            limits: h.limits(name),
        })
        .collect();
    Ok(Overview {
        hub,
        spaces,
        hosts,
        // Those a space can be given now: Claude (the form's own choice),
        // the others blackthorn knows once their program is installed
        // (Settings), and those of config.toml.
        agents: cfg
            .agent_names()
            .into_iter()
            .filter(|a| a == CLAUDE || cfg.spec(a).is_some_and(|s| !s.built_in || s.bin.is_file()))
            .collect(),
    })
}

/// Agent arguments that let it act without asking first.
pub fn unattended(args: &[String]) -> bool {
    args.iter().enumerate().any(|(i, a)| {
        a == "--dangerously-skip-permissions"
            || a == "--permission-mode=bypassPermissions"
            || a == "--permission-mode=auto"
            || (a == "--permission-mode"
                && args
                    .get(i + 1)
                    .is_some_and(|m| m == "bypassPermissions" || m == "auto"))
    })
}

fn net_view() -> NetView {
    let control = if tailscale_ips().is_empty() {
        None
    } else {
        Some(
            sys::output("tailscale", &["debug", "prefs"])
                .ok()
                .and_then(|p| control_name(&p))
                .unwrap_or_else(|| "Tailscale".into()),
        )
    };
    let route = sys::output("ip", &["-4", "route", "show", "default"]).unwrap_or_default();
    let (router, dev) = default_route(&route);
    let lan = dev.and_then(|d| {
        let a = sys::output("ip", &["-o", "-4", "addr", "show", "dev", &d]).ok()?;
        lan_of(&a)
    });
    NetView {
        control,
        lan,
        router,
    }
}

/// "Tailscale" for Tailscale's own server, else the server's host name,
/// from `tailscale debug prefs`.
fn control_name(prefs: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(prefs).ok()?;
    let url = v["ControlURL"].as_str().unwrap_or("");
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', ':'])
        .next()
        .unwrap_or("");
    Some(if host.is_empty() || host.ends_with("tailscale.com") {
        "Tailscale".into()
    } else {
        host.to_string()
    })
}

/// The gateway and device of `ip -4 route show default`.
fn default_route(out: &str) -> (Option<IpAddr>, Option<String>) {
    let line = out.lines().next().unwrap_or("");
    let w: Vec<&str> = line.split_whitespace().collect();
    let after = |k: &str| w.windows(2).find(|p| p[0] == k).map(|p| p[1].to_string());
    (after("via").and_then(|v| v.parse().ok()), after("dev"))
}

/// "192.168.10.0/24" from `ip -o -4 addr show dev X`.
fn lan_of(out: &str) -> Option<String> {
    let cidr = out.split_whitespace().skip_while(|w| *w != "inet").nth(1)?;
    let (addr, len) = cidr.split_once('/')?;
    let addr: std::net::Ipv4Addr = addr.parse().ok()?;
    let len: u32 = len.parse().ok().filter(|l| *l <= 32)?;
    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    let net = std::net::Ipv4Addr::from(u32::from(addr) & mask);
    Some(format!("{net}/{len}"))
}

pub fn claude_version(cfg: &Config) -> Option<String> {
    asked_once(&cfg.claude_bin, || {
        sys::output("timeout", &["10", cfg.claude_bin.to_str()?, "--version"])
            .ok()
            .map(|v| v.trim().to_string())
    })
}

pub fn codex_version(cfg: &Config) -> Option<String> {
    if !cfg.codex_bin.exists() {
        return None;
    }
    asked_once(&cfg.codex_bin, || {
        sys::output("timeout", &["10", cfg.codex_bin.to_str()?, "--version"])
            .ok()
            .map(|v| v.trim().to_string())
    })
}

/// What `ask` says of the program at `bin`, kept until its file changes:
/// some take half a second to say their version.
pub(crate) fn asked_once(bin: &Path, ask: impl FnOnce() -> Option<String>) -> Option<String> {
    type Known = BTreeMap<PathBuf, ((std::time::SystemTime, u64), String)>;
    static KNOWN: std::sync::Mutex<Known> = std::sync::Mutex::new(BTreeMap::new());
    let m = std::fs::metadata(bin).ok()?;
    let stamp = (m.modified().ok()?, m.len());
    if let Some((at, v)) = KNOWN.lock().ok()?.get(bin) {
        if *at == stamp {
            return Some(v.clone());
        }
    }
    let v = ask()?;
    KNOWN
        .lock()
        .ok()?
        .insert(bin.to_path_buf(), (stamp, v.clone()));
    Some(v)
}

/// Whether systemd says the clock is synchronised (timedatectl).
pub fn clock_synced() -> Option<bool> {
    match sys::output("timedatectl", &["show", "-p", "NTPSynchronized", "--value"])
        .ok()?
        .trim()
    {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

fn memory_available_mb() -> Option<u64> {
    let mem = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = mem.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

/// Claude Code keeps each conversation in ~/.claude/projects/<dir>/<id>.jsonl.
fn recent_chats(key: &str, now: u64) -> usize {
    let projects = paths::space_home(key).join(".claude/projects");
    let Ok(dirs) = std::fs::read_dir(projects) else {
        return 0;
    };
    let cutoff = UNIX_EPOCH + Duration::from_secs(now.saturating_sub(86_400));
    dirs.flatten()
        .filter_map(|d| std::fs::read_dir(d.path()).ok())
        .flat_map(|f| f.flatten())
        .filter(|f| f.path().extension().is_some_and(|e| e == "jsonl"))
        .filter(|f| {
            f.metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|m| m >= cutoff)
        })
        .count()
}

/// The model a Claude space last answered with, from the end of its newest
/// transcript.
fn last_model(key: &str) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 256 * 1024;
    let newest = chat_files(key)
        .into_iter()
        .filter_map(|(_, p)| Some((std::fs::symlink_metadata(&p).ok()?.modified().ok()?, p)))
        .max_by_key(|(m, _)| *m)?
        .1;
    // Checked again as it is opened: the space may have swapped in a FIFO.
    let mut f = sys::open_own(&newest, space_uid(key).ok()?).ok()?;
    let len = f.metadata().ok()?.len();
    if len > TAIL {
        f.seek(SeekFrom::Start(len - TAIL)).ok()?;
    }
    let mut buf = Vec::new();
    f.take(TAIL).read_to_end(&mut buf).ok()?;
    String::from_utf8_lossy(&buf)
        .lines()
        .rev()
        .filter(|l| l.contains("\"assistant\"") && l.contains("\"model\""))
        .find_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).ok()?;
            let m = v["message"]["model"].as_str()?;
            m.starts_with("claude").then(|| m.to_string())
        })
}

/// "claude-opus-5-5" -> "Opus 5.5", "claude-3-5-sonnet-20241022" ->
/// "Sonnet 3.5"; anything else as it is.
pub fn model_name(id: &str) -> String {
    let Some(rest) = id.strip_prefix("claude-") else {
        return id.to_string();
    };
    let parts: Vec<&str> = rest.split('-').collect();
    let Some(family) = parts
        .iter()
        .find(|p| p.chars().all(|c| c.is_ascii_alphabetic()))
    else {
        return id.to_string();
    };
    let version: Vec<&str> = parts
        .iter()
        .filter(|p| !p.is_empty() && p.len() <= 2 && p.chars().all(|c| c.is_ascii_digit()))
        .copied()
        .collect();
    let mut name: String = family[..1].to_ascii_uppercase();
    name.push_str(&family[1..]);
    if !version.is_empty() {
        name.push(' ');
        name.push_str(&version.join("."));
    }
    name
}

pub fn describe_until(until: Option<u64>, now: u64) -> String {
    match until {
        None => "until removed".into(),
        Some(u) => format!(
            "for {}",
            humantime::format_duration(Duration::from_secs(
                u.saturating_sub(now).div_ceil(60) * 60
            ))
        ),
    }
}

/// "52m", "1h 5m": time left until `u`, in whole minutes.
pub fn describe_left(u: u64, now: u64) -> String {
    humantime::format_duration(Duration::from_secs(u.saturating_sub(now).div_ceil(60) * 60))
        .to_string()
}

pub fn describe_block(b: &Block, now: u64) -> String {
    let mut s = match b.until {
        None => "BLOCKED".to_string(),
        Some(_) => format!("BLOCKED {}", describe_until(b.until, now)),
    };
    if let Some(r) = &b.reason {
        s.push_str(&format!(" ({r})"));
    }
    s
}

pub fn rfc3339(t: u64) -> String {
    humantime::format_rfc3339_seconds(UNIX_EPOCH + Duration::from_secs(t)).to_string()
}

pub fn parse_duration(d: &str) -> Result<u64> {
    Ok(humantime::parse_duration(d)
        .with_context(|| format!("{d:?} is not a duration; try 30m, 2h or 1d"))?
        .as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_addresses() {
        let p = |a: &str| is_public(&a.parse().unwrap());
        assert!(p("142.93.86.50"));
        assert!(p("2604:a880:400:d0::1"));
        assert!(!p("192.168.10.106"));
        assert!(!p("10.0.0.5"));
        assert!(!p("100.72.0.6"));
        assert!(!p("fd7a:115c:a1e0::6"));
        assert!(!p("127.0.0.1"));
        assert!(!p("169.254.1.1"));
        assert!(!p("fe80::1"));
    }

    #[test]
    fn networks_of_the_hub() {
        assert_eq!(
            control_name(r#"{"ControlURL":"https://headscale.example.com:443/"}"#).as_deref(),
            Some("headscale.example.com")
        );
        assert_eq!(
            control_name(r#"{"ControlURL":"https://controlplane.tailscale.com"}"#).as_deref(),
            Some("Tailscale")
        );
        assert_eq!(
            default_route("default via 192.168.10.1 dev ens18 proto static onlink \n"),
            (Some("192.168.10.1".parse().unwrap()), Some("ens18".into()))
        );
        assert_eq!(default_route(""), (None, None));
        assert_eq!(
            lan_of("2: ens18    inet 192.168.10.106/24 brd 192.168.10.255 scope global ens18\\       valid_lft forever").as_deref(),
            Some("192.168.10.0/24")
        );
        assert!(unattended(&[
            "--permission-mode".into(),
            "bypassPermissions".into()
        ]));
        assert!(unattended(&["--dangerously-skip-permissions".into()]));
        assert!(!unattended(&[
            "--permission-mode".into(),
            "acceptEdits".into()
        ]));
    }

    #[test]
    fn setting_checks() {
        let ip = |s: &str| -> IpAddr { s.parse().unwrap() };
        let mut state = State::default();
        state.hosts.insert(
            "fig".into(),
            Host {
                address: ip("100.72.0.3"),
                port: 22,
                user: "root".into(),
                host_keys: vec![],
                os: Os::Linux,
                block: None,
                readonly: None,
                setup: None,
                setup_version: 0,
                rootless_docker: false,
                accounts: Default::default(),
                pending: Vec::new(),
                problem: None,
                ca: false,
                ca_problem: None,
                key_dropped: false,
                open_from: false,
            },
        );
        let local = [ip("127.0.0.1"), ip("100.64.0.10")];
        let me = Some(ip("100.64.0.2"));
        let mut cfg = Config {
            web: crate::config::Web {
                listen: vec!["0.0.0.0:7180".parse().unwrap()],
                ..Default::default()
            },
            ..Config::default()
        };
        assert!(check_settings(&cfg, &state, me, true, &local).is_ok());
        cfg.inbound.admin_from = vec![ip("100.64.0.5")];
        let e = check_settings(&cfg, &state, me, true, &local).unwrap_err();
        assert!(e.to_string().contains("lock you out"), "{e}");
        assert!(check_settings(&cfg, &state, None, false, &local).is_ok());
        cfg.inbound.admin_from = vec![ip("100.64.0.2"), ip("100.72.0.3")];
        assert!(check_settings(&cfg, &state, me, true, &local).is_err());
        cfg.inbound.admin_from = vec![ip("100.64.0.2")];
        cfg.never_manage = vec![ip("100.72.0.3")];
        assert!(check_settings(&cfg, &state, me, true, &local).is_err());
        cfg.never_manage = vec![];
        cfg.web.listen = vec!["100.64.0.10:7180".parse().unwrap()];
        assert!(check_settings(&cfg, &state, me, true, &local).is_ok());
        cfg.web.listen = vec!["100.64.0.99:7180".parse().unwrap()];
        assert!(check_settings(&cfg, &state, me, true, &local).is_err());
        cfg.web.listen = vec![];
        assert!(check_settings(&cfg, &state, me, true, &local).is_err());
        assert!(check_settings(&cfg, &state, me, false, &local).is_ok());
    }

    #[test]
    fn lists_and_addresses() {
        let v: Vec<IpAddr> = parse_list("k", "100.64.0.2, 100.64.0.3 ,fd7a::1").unwrap();
        assert_eq!(v.len(), 3);
        assert!(parse_list::<IpAddr>("k", "").unwrap().is_empty());
        assert!(parse_list::<IpAddr>("k", "laptop").is_err());
        let out = "1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever\n\
                   2: ens18    inet 192.168.10.106/24 brd 192.168.10.255 scope global ens18\n\
                   3: tailscale0    inet6 fd7a:115c:a1e0::1/128 scope global\n";
        let a = parse_ip_addr(out);
        assert_eq!(a.len(), 3);
        assert!(a.contains(&"192.168.10.106".parse().unwrap()));
    }

    #[test]
    fn live_chats_and_tailscale_status() {
        assert_eq!(
            session_of(r#"{"pid":42,"sessionId":"4a1f0c2e-1111","kind":"bg","cwd":"/w"}"#)
                .as_deref(),
            Some("4a1f0c2e-1111")
        );
        assert_eq!(session_of("{}"), None);
        assert_eq!(session_of("not json"), None);

        let mut v = TailscaleView::default();
        read_tailscale_status(
            &mut v,
            r#"{"BackendState":"Running","AuthURL":"","Self":{"DNSName":"hub.tail1.ts.net.",
               "TailscaleIPs":["100.64.0.10","fd7a:115c:a1e0::a"]},"CurrentTailnet":{"Name":"me@example.com"},
               "Peer":{"a":{"Online":true},"b":{"Online":false}}}"#,
        );
        assert_eq!(v.state, "Running");
        assert_eq!(v.auth_url, None);
        assert_eq!(v.name.as_deref(), Some("hub.tail1.ts.net"));
        assert_eq!(v.ips.len(), 2);
        assert_eq!((v.peers, v.online), (2, 1));
        assert_eq!(v.web_url(), None, "off");
        v.web_client = true;
        assert_eq!(v.web_url().as_deref(), Some("http://100.64.0.10:5252/"));
        v.control = Some("Tailscale".into());
        assert!(v.console_url().is_some());
        v.control = Some("headscale.example.com".into());
        assert!(v.console_url().is_none(), "no console for your own server");

        let mut w = TailscaleView::default();
        read_tailscale_status(
            &mut w,
            r#"{"BackendState":"NeedsLogin","AuthURL":"https://login.tailscale.com/a/x"}"#,
        );
        assert_eq!(w.state, "NeedsLogin");
        assert_eq!(
            w.auth_url.as_deref(),
            Some("https://login.tailscale.com/a/x")
        );
    }

    #[test]
    fn settings_keep_comments() {
        let text = "# mine\nnever_manage = []\n\n[inbound]\n# my devices\nadmin_from = []\n";
        let mut doc: toml_edit::DocumentMut = text.parse().unwrap();
        doc["inbound"]["admin_from"] = toml_list(&["100.64.0.2".parse::<IpAddr>().unwrap()]);
        doc["web"]["listen"] = toml_list(&["0.0.0.0:7180".parse::<SocketAddr>().unwrap()]);
        let out = doc.to_string();
        assert!(out.contains("# my devices"), "{out}");
        let c: Config = toml::from_str(&out).unwrap();
        assert_eq!(
            c.inbound.admin_from,
            vec!["100.64.0.2".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(c.web.listen.len(), 1);
    }

    #[test]
    fn route_sources() {
        let lan = "192.168.10.5 dev ens18 src 192.168.10.106 uid 0 \n    cache \n";
        assert_eq!(route_source(lan), Some("192.168.10.106".parse().unwrap()));
        let tailnet = "100.72.0.3 dev tailscale0 table 52 src 100.64.0.10 uid 0 \n    cache \n";
        assert_eq!(route_source(tailnet), Some("100.64.0.10".parse().unwrap()));
        assert_eq!(route_source(""), None);
        assert_eq!(route_source("unreachable 10.9.9.9"), None);
    }

    #[test]
    fn targets() {
        assert_eq!(
            parse_target("root@100.72.0.3").unwrap(),
            ("root".into(), "100.72.0.3".parse().unwrap())
        );
        assert_eq!(
            parse_target("me@[fd7a::1]").unwrap().1,
            "fd7a::1".parse::<IpAddr>().unwrap()
        );
        assert!(parse_target("100.72.0.3").is_err());
        assert!(parse_target("root@nas.local").is_err());
        assert!(parse_target("-oProxyCommand=x@1.2.3.4").is_err());
    }

    #[test]
    fn block_descriptions() {
        let forever = Block {
            since: 0,
            until: None,
            reason: None,
        };
        assert_eq!(describe_block(&forever, 5), "BLOCKED");
        let b = Block {
            since: 0,
            until: Some(3600),
            reason: Some("upgrade".into()),
        };
        assert_eq!(describe_block(&b, 0), "BLOCKED for 1h (upgrade)");
        assert_eq!(describe_until(Some(3000), 0), "for 50m");
    }

    #[test]
    fn refuses_admin_devices_and_never_manage() {
        let mut cfg = Config {
            never_manage: vec!["100.64.0.4".parse().unwrap()],
            ..Default::default()
        };
        cfg.inbound.admin_from = vec!["100.64.0.2".parse().unwrap()];
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(refuse_address(&cfg, ip("100.64.0.4"), None).is_err());
        assert!(refuse_address(&cfg, ip("100.64.0.2"), None).is_err());
        assert!(refuse_address(&cfg, ip("100.64.0.9"), Some(ip("100.64.0.9"))).is_err());
        assert!(refuse_address(&cfg, ip("100.64.0.9"), Some(ip("100.64.0.2"))).is_ok());
    }

    #[test]
    fn login_url_from_screen() {
        let screen = "Opening browser to sign in…\nIf the browser didn't open, visit: \
                      https://claude.com/cai/oauth/authorize?code=true&state=x\n\
                      Paste code here if prompted >";
        assert_eq!(
            find_login_url(screen).unwrap(),
            "https://claude.com/cai/oauth/authorize?code=true&state=x"
        );
        assert!(find_login_url("nothing").is_none());
        assert!(says_signed_out(
            "Error: You must be logged in to use Remote Control.\n\nRemote Control is only available"
        ));
        assert!(!says_signed_out("blackthorn: starting space a"));
    }

    #[test]
    fn a_terminal_tells_what_the_unit_does_not() {
        // As three spaces of one hub stood, each with an active unit.
        let signed_out = "blackthorn: starting space a\n\
            Error: You must be logged in to use Remote Control.\n\n\
            Remote Control is only available with claude.ai subscriptions. Run `claude auth login` to sign in.\n\
            blackthorn: /usr/local/bin/claude exited with exit status: 1\n\
            blackthorn: restarting in 300s\n";
        assert_eq!(screen_trouble(signed_out), Some("needs login"));
        // Between two tries it is no better.
        let again = format!("{signed_out}blackthorn: starting space a\n");
        assert_eq!(screen_trouble(&again), Some("needs login"));
        let failing = "blackthorn: starting space a\n\
            Error: This folder is already served by a terminal `claude remote-control` on this device.\n\
            blackthorn: /usr/local/bin/claude exited with exit status: 69\n\
            blackthorn: restarting in 30s\n";
        assert_eq!(screen_trouble(failing), Some("failed"));
        // It came up on a later try.
        let ready =
            format!("{failing}blackthorn: starting space a\n·✔︎· Ready · fig\n    Capacity: 0/8\n");
        assert_eq!(screen_trouble(&ready), None);
        let asks = "blackthorn: starting space a\n\
            Take this session with you and pick up right where you left off on any device.\n\
            control. Press Ctrl+C to stop.\n\nEnable Remote Control? (y/n) \n";
        assert_eq!(screen_trouble(asks), Some("waiting for you"));
        assert!(asks_remote_control(asks));
        assert!(!asks_remote_control(&ready));
        assert_eq!(screen_trouble("blackthorn: starting space a\n"), None);
        assert_eq!(screen_trouble(""), None);
        // A bridge's log, which never asks.
        assert_eq!(
            screen_trouble("blackthorn: starting space a\n2026-12-20T05:40:36Z Codex is ready\n"),
            None
        );
        assert_eq!(url_host("https://claude.com/cai/oauth"), "claude.com");
        assert_eq!(
            url_host("https://auth.openai.com:443/x?y"),
            "auth.openai.com"
        );
        assert_eq!(
            url_host("https://claude.ai@evil.example/oauth"),
            "evil.example"
        );
        assert!(login_host_known("accounts.google.com"));
        assert!(login_host_known("Claude.ai"));
        assert!(!login_host_known("evil.example"));
        assert!(!login_host_known("notclaude.ai"));
        assert!(!login_host_known("claude.ai.evil.example"));
        assert!(!login_host_known(""));
    }

    #[test]
    fn claude_gets_the_id_and_the_name() {
        assert_eq!(
            claude_name("9cf982e0-1111-4222-8333-444455556666", "test-chat-111"),
            "9cf982e0 test-chat-111"
        );
        assert!(check_chat_name(" \n").is_err());
        assert_eq!(check_chat_name(" web check ").unwrap(), "web check");
    }

    #[test]
    fn a_move_knows_the_same_machine_by_its_host_keys() {
        let rec = vec![
            "ssh-ed25519 AAAA1 root@a".to_string(),
            "ssh-rsa BBBB2".to_string(),
        ];
        assert!(same_machine(&rec, &["ssh-ed25519 AAAA1".to_string()]));
        assert!(same_machine(
            &rec,
            &[
                "ecdsa-sha2-nistp256 CCC".to_string(),
                "ssh-rsa BBBB2 x".to_string()
            ]
        ));
        assert!(!same_machine(&rec, &["ssh-ed25519 ZZZZ".to_string()]));
        assert!(!same_machine(&[], &["ssh-ed25519 AAAA1".to_string()]));
        assert!(hub_itself("127.0.0.1".parse().unwrap()));
        assert!(
            !hub_itself("192.0.2.1".parse().unwrap()),
            "TEST-NET is nobody's here"
        );
    }

    #[test]
    fn the_hub_shows_a_name_without_the_ids_start() {
        let id = "79d6062b-e6fb-43c1-81a7-ed350c24416c";
        assert_eq!(
            shown_title(id, "79d6062b travel-record".into()),
            "travel-record"
        );
        assert_eq!(shown_title(id, "travel-record".into()), "travel-record");
        assert_eq!(shown_title(id, "79d6062b".into()), "79d6062b");
        assert_eq!(shown_title(id, "79d6062bx y".into()), "79d6062bx y");
    }

    #[test]
    fn chat_titles() {
        let t = |lines: &[&str]| chat_title(&lines.join("\n"));
        let user =
            r#"{"type":"user","message":{"role":"user","content":"fix the   nginx config"}}"#;
        let meta = r#"{"type":"user","isMeta":true,"message":{"content":"<command-name>/clear</command-name>"}}"#;
        let blocks =
            r#"{"type":"user","message":{"content":[{"type":"text","text":"check disk usage"}]}}"#;
        assert_eq!(t(&[meta, user]).as_deref(), Some("fix the nginx config"));
        assert_eq!(t(&[blocks]).as_deref(), Some("check disk usage"));
        let ai = r#"{"type":"ai-title","aiTitle":"Nginx config fix","sessionId":"x"}"#;
        assert_eq!(t(&[user, ai]).as_deref(), Some("Nginx config fix"));
        let named = r#"{"type":"custom-title","customTitle":"web server","sessionId":"x"}"#;
        let renamed = r#"{"type":"custom-title","customTitle":"proxy","sessionId":"x"}"#;
        assert_eq!(t(&[user, named, ai, renamed]).as_deref(), Some("proxy"));
        let cleared = r#"{"type":"custom-title","customTitle":"","sessionId":"x"}"#;
        assert_eq!(
            t(&[user, named, cleared]).as_deref(),
            Some("fix the nginx config")
        );
        assert_eq!(t(&[meta]), None);
        assert_eq!(t(&["not json", ""]), None);
        let long = format!(
            r#"{{"type":"user","message":{{"content":"{}"}}}}"#,
            "x".repeat(200)
        );
        assert_eq!(t(&[&long]).unwrap().chars().count(), 80);
    }

    #[test]
    fn model_names() {
        assert_eq!(model_name("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(model_name("claude-fable-5-2"), "Fable 5.2");
        assert_eq!(model_name("claude-sonnet-4-5-20250929"), "Sonnet 4.5");
        assert_eq!(model_name("claude-3-5-sonnet-20241022"), "Sonnet 3.5");
        assert_eq!(model_name("claude-haiku-5-5"), "Haiku 5.5");
        assert_eq!(model_name("gpt-5"), "gpt-5");
    }

    #[test]
    fn a_space_stands_as_its_agents_do() {
        let of = |a: &[&'static str]| space_state(a.iter().copied());
        assert_eq!(of(&["running", "running"]), "running");
        assert_eq!(of(&["running", "needs login"]), "needs login");
        assert_eq!(of(&["running", "unsupported"]), "running");
        assert_eq!(of(&["unsupported", "failed"]), "failed");
        assert_eq!(of(&["unsupported"]), "unsupported");
        assert_eq!(of(&[]), "no agent");
    }

    #[test]
    fn a_version_is_asked_once_until_the_program_changes() {
        let bin = std::env::temp_dir().join(format!("thorn-asked-{}", std::process::id()));
        std::fs::write(&bin, "1").unwrap();
        assert_eq!(asked_once(&bin, || None), None);
        assert_eq!(asked_once(&bin, || Some("1".into())).as_deref(), Some("1"));
        assert_eq!(asked_once(&bin, || Some("x".into())).as_deref(), Some("1"));
        std::fs::write(&bin, "22").unwrap();
        assert_eq!(asked_once(&bin, || Some("2".into())).as_deref(), Some("2"));
        std::fs::remove_file(&bin).unwrap();
        assert_eq!(asked_once(&bin, || Some("3".into())), None);
    }

    #[test]
    fn versions_and_release_tags() {
        assert_eq!(parse_version("v0.4.1"), Some((0, 4, 1)));
        assert_eq!(parse_version("0.10.0"), Some((0, 10, 0)));
        assert!(parse_version("v0.10.0") > parse_version("v0.9.9"));
        assert_eq!(parse_version("v0.4.1-rc1"), None);
        assert_eq!(parse_version("v0.4"), None);
        assert_eq!(parse_version("v0.4.1.2"), None);
        assert_eq!(parse_version("v0.4.1; rm -rf /"), None);
        assert_eq!(
            parse_release_tag("https://github.com/frakw/blackthorn/releases/tag/v0.4.0").as_deref(),
            Some("v0.4.0")
        );
        assert_eq!(
            parse_release_tag("https://github.com/frakw/blackthorn/releases/tag/v1;x"),
            None
        );
        assert_eq!(parse_release_tag(""), None);
    }

    #[test]
    fn tailnet_devices() {
        let status = r#"{
          "Self": {"HostName": "home-hub", "TailscaleIPs": ["100.72.0.6", "fd7a:115c:a1e0::6"], "OS": "linux", "Online": true},
          "Peer": {
            "k1": {"HostName": "rosemary", "TailscaleIPs": ["100.72.0.2"], "OS": "macOS", "Online": true},
            "k2": {"HostName": "", "DNSName": "basil.tail.example.", "TailscaleIPs": ["100.72.0.4"], "OS": "android", "Online": false}
          }
        }"#;
        let p = parse_tailscale_status(status);
        assert_eq!(p.len(), 3);
        assert!(p[0].hub && p[0].name == "home-hub" && p[0].ips.len() == 2);
        assert_eq!(p[1].name, "basil");
        assert!(!p[1].online);
        assert_eq!(p[2].name, "rosemary");
        assert_eq!(p[2].ips, vec!["100.72.0.2".parse::<IpAddr>().unwrap()]);
        assert!(parse_tailscale_status("not json").is_empty());
    }
}
