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
    #[serde(default)]
    pub remote: Option<crate::agents::Remote>,
}

impl SpaceView {
    /// Its agent of this kind.
    pub fn agent(&self, agent: &str) -> Option<&AgentView> {
        self.agents.iter().find(|a| a.agent == agent)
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

pub fn overview(with_version: bool) -> Result<Overview> {
    let (cfg, state) = ctx::read_only()?;
    let t = now();
    let hub = HubView {
        hostname: sys::hostname(),
        firewall_loaded: crate::firewall::show().is_ok(),
        timer: sys::unit_state(units::TICK_TIMER),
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
        clock_synced: clock_synced(),
        net: net_view(),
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
                        state: agent_state(&cfg, r),
                        memory_mb: sys::unit_memory(&unit).map(|b| b / 1_048_576),
                        stale: space_uid(&r.key).is_ok_and(|uid| replaced.contains(&uid)),
                        chats_24h: (r.agent == CLAUDE).then(|| recent_chats(&r.key, t)),
                        model: (r.agent == CLAUDE)
                            .then(|| last_model(&r.key))
                            .flatten()
                            .map(|m| model_name(&m)),
                        dir: r.dir.clone(),
                        unattended: unattended(&r.args)
                            || (r.agent == CLAUDE && unattended(&cfg.claude_args))
                            || r.auto_allow == crate::state::AutoAllow::All,
                        acp: cfg.acp(&r.agent),
                        auto_allow: r.auto_allow.word().to_string(),
                        sign_in: spec.as_ref().map(|a| a.sign_in).unwrap_or_default(),
                        remote: spec.as_ref().and_then(|a| a.remote),
                    }
                })
                .collect();
            let state_str = agents.iter().find(|a| a.state != "running").map_or_else(
                || {
                    if agents.is_empty() {
                        "no agent".to_string()
                    } else {
                        "running".to_string()
                    }
                },
                |a| a.state.clone(),
            );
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
        agents: cfg.agent_names(),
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
    sys::output("timeout", &["10", cfg.claude_bin.to_str()?, "--version"])
        .ok()
        .map(|v| v.trim().to_string())
}

pub fn codex_version(cfg: &Config) -> Option<String> {
    if !cfg.codex_bin.exists() {
        return None;
    }
    sys::output("timeout", &["10", cfg.codex_bin.to_str()?, "--version"])
        .ok()
        .map(|v| v.trim().to_string())
}

// ---------------------------------------------------------------- codex

pub const CODEX_UNIT: &str = "blackthorn-codex-install.service";
const CODEX_INSTALLER: &str = "https://chatgpt.com/codex/install.sh";
/// Where OpenAI's installer puts Codex for the hub: root-owned, so spaces
/// run it but cannot change it.
const CODEX_DIR: &str = "/opt/codex";

/// Codex on the hub, for the Settings page.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CodexView {
    /// `codex --version`, when installed.
    pub version: Option<String>,
    /// An install or update is running.
    pub running: bool,
    /// The last one failed (see its journal).
    pub failed: bool,
}

pub fn codex_view() -> Result<CodexView> {
    let (cfg, _) = ctx::read_only()?;
    let st = sys::unit_state(CODEX_UNIT);
    Ok(CodexView {
        version: codex_version(&cfg),
        running: matches!(st.as_str(), "active" | "activating"),
        failed: st == "failed",
    })
}

/// Installs or updates Codex with OpenAI's installer, in its own systemd
/// unit, into /opt/codex, and links `codex_bin` to it. Spaces running
/// Codex pick up the new version when they restart.
pub fn codex_install() -> Result<()> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    installer_free(CODEX_UNIT, "Codex")?;
    let bin = cfg.codex_bin.to_str().context("codex_bin path")?;
    if !bin.starts_with('/') || bin.contains(|c: char| c == '\'' || c.is_whitespace()) {
        bail!("codex_bin must be a plain absolute path");
    }
    let script = format!(
        "set -eu; umask 022; t=$(mktemp -d); trap 'rm -rf \"$t\"' EXIT; \
         curl -fsSL --proto '=https' -o \"$t/install.sh\" {CODEX_INSTALLER}; \
         mkdir -p {CODEX_DIR}; \
         HOME=\"$t\" CODEX_HOME={CODEX_DIR} CODEX_INSTALL_DIR={CODEX_DIR}/bin CODEX_NON_INTERACTIVE=1 \
         sh \"$t/install.sh\" </dev/null; \
         chmod -R go+rX,go-w {CODEX_DIR}; \
         {CODEX_DIR}/bin/codex --version; \
         ln -sfn {CODEX_DIR}/bin/codex '{bin}.new'; mv -Tf '{bin}.new' '{bin}'"
    );
    run_installer(CODEX_UNIT, "blackthorn: install Codex", &script)
}

/// Runs an install script in a systemd unit of its own, so it outlives the
/// request that started it and its output is in the journal.
fn run_installer(unit: &str, what: &str, script: &str) -> Result<()> {
    sys::run(
        "systemd-run",
        &[
            "--unit",
            unit,
            "--quiet",
            "--description",
            what,
            "/bin/sh",
            "-c",
            script,
        ],
    )?;
    Ok(())
}

/// Clears an install unit's last failure; refused while one runs.
fn installer_free(unit: &str, what: &str) -> Result<()> {
    if matches!(sys::unit_state(unit).as_str(), "active" | "activating") {
        bail!("{what} is already being installed (journalctl -u {unit})");
    }
    let _ = sys::systemctl(&["reset-failed", unit]);
    Ok(())
}

// ---------------------------------------------------------------- antigravity

pub const ANTIGRAVITY_UNIT: &str = "blackthorn-antigravity-install.service";
/// Where the Antigravity CLI goes: root-owned, so spaces run it but cannot
/// change it (nor can its own updater).
const ANTIGRAVITY_DIR: &str = "/opt/antigravity";
/// Where Google lists the newest Antigravity CLI for each platform.
const ANTIGRAVITY_MANIFESTS: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";

pub fn antigravity_version(cfg: &Config) -> Option<String> {
    if !cfg.antigravity_bin.exists() {
        return None;
    }
    sys::output(
        "timeout",
        &["20", cfg.antigravity_bin.to_str()?, "--version"],
    )
    .ok()
    .and_then(|v| {
        v.lines()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim().to_string())
    })
}

/// The Antigravity CLI on the hub, for the Settings page: as for Codex.
pub fn antigravity_view() -> Result<CodexView> {
    let (cfg, _) = ctx::read_only()?;
    let st = sys::unit_state(ANTIGRAVITY_UNIT);
    Ok(CodexView {
        version: antigravity_version(&cfg),
        running: matches!(st.as_str(), "active" | "activating"),
        failed: st == "failed",
    })
}

/// Installs or updates the Antigravity CLI, in its own systemd unit: the
/// newest build Google lists for this platform, checked against the
/// SHA-512 the list gives, into /opt/antigravity; `antigravity_bin` links
/// to it. Antigravity spaces use the new version once restarted. Gemini
/// CLI as v0.25 installed it (Node.js and all, in /opt/gemini) goes.
pub fn antigravity_install() -> Result<()> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    installer_free(ANTIGRAVITY_UNIT, "Antigravity")?;
    let bin = cfg
        .antigravity_bin
        .to_str()
        .context("antigravity_bin path")?;
    if !bin.starts_with('/') || bin.contains(|c: char| c == '\'' || c.is_whitespace()) {
        bail!("antigravity_bin must be a plain absolute path");
    }
    let d = ANTIGRAVITY_DIR;
    let m = ANTIGRAVITY_MANIFESTS;
    let script = format!(
        "set -eu; umask 022; t=$(mktemp -d); trap 'rm -rf \"$t\"' EXIT; \
         case $(uname -m) in x86_64|amd64) a=amd64 ;; aarch64|arm64) a=arm64 ;; \
           *) echo \"no Antigravity CLI for $(uname -m)\" >&2; exit 1 ;; esac; \
         if ldd /bin/ls 2>&1 | grep -q musl; then a=${{a}}_musl; fi; \
         curl -fsSL --proto '=https' -o \"$t/m.json\" {m}/linux_$a.json; \
         field() {{ sed -n \"s/.*\\\"$1\\\"[[:space:]]*:[[:space:]]*\\\"\\([^\\\"]*\\)\\\".*/\\1/p\" \"$t/m.json\" | head -1; }}; \
         v=$(field version); u=$(field url); h=$(field sha512); \
         case $u in https://storage.googleapis.com/*) ;; \
           *) echo \"unexpected download address: $u\" >&2; exit 1 ;; esac; \
         if [ ${{#h}} -ne 128 ]; then echo 'the list gives no SHA-512' >&2; exit 1; fi; \
         echo \"Antigravity CLI $v\"; \
         curl -fsSL --proto '=https' -o \"$t/agy.tar.gz\" \"$u\"; \
         echo \"$h  $t/agy.tar.gz\" | sha512sum -c --quiet -; \
         tar -xzf \"$t/agy.tar.gz\" -C \"$t\" --no-same-owner antigravity; \
         mkdir -p {d}; chmod 755 {d}; \
         install -m 755 -o root -g root \"$t/antigravity\" {d}/agy.new; mv -f {d}/agy.new {d}/agy; \
         ln -sfn {d}/agy '{bin}.new'; mv -Tf '{bin}.new' '{bin}'; \
         if [ -f /usr/local/bin/gemini ] && grep -q 'Written by blackthorn: Gemini CLI' /usr/local/bin/gemini; then \
           rm -f /usr/local/bin/gemini; rm -rf /opt/gemini; echo 'removed Gemini CLI'; fi; \
         HOME=\"$t\" timeout 60 '{bin}' --version"
    );
    run_installer(
        ANTIGRAVITY_UNIT,
        "blackthorn: install Antigravity CLI",
        &script,
    )
}

// ---------------------------------------------------------------- claude

pub const CLAUDE_UNIT: &str = "blackthorn-claude-install.service";
const CLAUDE_INSTALLER: &str = "https://claude.ai/install.sh";

/// Claude Code on the hub, for the Settings page: as for Codex.
pub fn claude_view() -> Result<CodexView> {
    let (cfg, _) = ctx::read_only()?;
    let st = sys::unit_state(CLAUDE_UNIT);
    Ok(CodexView {
        version: claude_version(&cfg),
        running: matches!(st.as_str(), "active" | "activating"),
        failed: st == "failed",
    })
}

/// Installs or updates Claude Code with Anthropic's installer, in its own
/// systemd unit: it installs into a throwaway home, and the binary is
/// copied to `claude_bin`, root-owned, where spaces run it but cannot
/// change it. New Claude sessions use the new version; running ones keep
/// theirs until the space restarts.
pub fn claude_install() -> Result<()> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    installer_free(CLAUDE_UNIT, "Claude Code")?;
    let bin = cfg.claude_bin.to_str().context("claude_bin path")?;
    if !bin.starts_with('/') || bin.contains(|c: char| c == '\'' || c.is_whitespace()) {
        bail!("claude_bin must be a plain absolute path");
    }
    let script = format!(
        "set -eu; umask 022; t=$(mktemp -d); trap 'rm -rf \"$t\"' EXIT; \
         curl -fsSL --proto '=https' -o \"$t/install.sh\" {CLAUDE_INSTALLER}; \
         HOME=\"$t\" CLAUDE_INSTALL_ALLOW_SUDO=1 bash \"$t/install.sh\" </dev/null; \
         src=$(readlink -f \"$t/.local/bin/claude\"); test -x \"$src\"; \
         \"$src\" --version; \
         install -o root -g root -m 755 \"$src\" '{bin}.new'; mv -Tf '{bin}.new' '{bin}'"
    );
    run_installer(CLAUDE_UNIT, "blackthorn: install Claude Code", &script)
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

// ---------------------------------------------------------------- spaces

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewSpace {
    pub host: String,
    /// Its agents (each at most once). Default: claude.
    #[serde(default)]
    pub agents: Vec<String>,
    /// Default: <host>-<agent>.
    pub name: Option<String>,
    #[serde(default)]
    pub single: bool,
    /// Claude: no Remote Control; use it from the hub's terminal only.
    #[serde(default)]
    pub local: bool,
    pub rc_name: Option<String>,
    /// Extra arguments for its agent (with one agent only).
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra arguments for each of its agents, by agent.
    #[serde(default)]
    pub agent_args: BTreeMap<String, Vec<String>>,
    /// Its usual login. Default: user where the machine has one, else
    /// read-only.
    #[serde(default)]
    pub access: Option<Access>,
    /// Root from the start: a time ("8h"), "forever", or "no". Default: 8h
    /// on a machine set up for logins of each space's own; on one reached
    /// only as root, until taken back (it has nothing less).
    #[serde(default)]
    pub root: Option<String>,
    /// The web account that made it (set by the API, not the form).
    #[serde(skip)]
    pub owner: Option<String>,
}

// ---------------------------------------------------------------- sharing

/// Whether a web account exists.
fn account_exists(name: &str) -> Result<bool> {
    Ok(
        crate::webauth::Users::load(Path::new(paths::WEB_USERS_FILE))?
            .users
            .contains_key(name),
    )
}

/// Shares a space with an account (view, use or manage), or (None) stops
/// sharing it. Not with its owner.
pub fn space_share(name: &str, account: &str, level: Option<Level>) -> Result<String> {
    sys::require_root()?;
    let mut ctx = Ctx::open()?;
    let s = ctx
        .state
        .spaces
        .get_mut(name)
        .with_context(|| format!("no space named {name}"))?;
    if s.owner.as_deref() == Some(account) {
        bail!("{account} owns {name}");
    }
    match level {
        Some(Level::Owner) => bail!("give a space to an account with thorn owner"),
        Some(l) => {
            if !account_exists(account)? {
                bail!("no account named {account} (thorn web user ls lists them)");
            }
            s.shares.insert(account.to_string(), l);
        }
        None => {
            if s.shares.remove(account).is_none() {
                bail!("{name} is not shared with {account}");
            }
        }
    }
    ctx.commit()?;
    Ok(match level {
        Some(l) => format!("{name} is shared with {account}: {l}"),
        None => format!("{name} is no longer shared with {account}"),
    })
}

/// Gives a space to another account. The one that owned it may still
/// manage it; None: only hub admins.
pub fn space_owner(name: &str, account: Option<&str>) -> Result<String> {
    sys::require_root()?;
    if let Some(a) = account {
        if !account_exists(a)? {
            bail!("no account named {a} (thorn web user ls lists them)");
        }
    }
    let mut ctx = Ctx::open()?;
    let s = ctx
        .state
        .spaces
        .get_mut(name)
        .with_context(|| format!("no space named {name}"))?;
    let old = s.owner.take();
    if let Some(o) = old.filter(|o| Some(o.as_str()) != account) {
        s.shares.insert(o, Level::Manage);
    }
    s.owner = account.map(String::from);
    if let Some(a) = account {
        s.shares.remove(a);
    }
    ctx.commit()?;
    Ok(match account {
        Some(a) => format!("{name} now belongs to {a}"),
        None => format!("{name} now belongs to the hub admins"),
    })
}

/// An account is gone: it owns and shares nothing any more.
pub fn forget_account(account: &str) -> Result<()> {
    let mut ctx = Ctx::open()?;
    for s in ctx.state.spaces.values_mut() {
        if s.owner.as_deref() == Some(account) {
            s.owner = None;
        }
        s.shares.remove(account);
    }
    ctx.commit()
}

/// An account has a new name: so do its spaces and shares.
pub fn rename_in_shares(old: &str, new: &str) -> Result<()> {
    let mut ctx = Ctx::open()?;
    for s in ctx.state.spaces.values_mut() {
        if s.owner.as_deref() == Some(old) {
            s.owner = Some(new.to_string());
        }
        if let Some(l) = s.shares.remove(old) {
            s.shares.insert(new.to_string(), l);
        }
    }
    ctx.commit()
}

pub fn logged_in(r: &Run) -> bool {
    // An API key the hub's bridge gives it (Antigravity: a Gemini API
    // key, in place of a Google account).
    if let Some(var) = crate::agents::built_in(&r.agent).and_then(|a| a.key_env) {
        if std::fs::read_to_string(r.home().join(acp_bridge::STORE).join(acp_bridge::ENV_FILE))
            .is_ok_and(|t| t.contains(&format!("{var}=")))
        {
            return true;
        }
    }
    match credentials_file(r) {
        Some(f) => f.exists(),
        None => true,
    }
}

/// Where an agent keeps its sign-in, for the agents blackthorn signs in
/// (Claude Code, Codex; for Antigravity with a Google account, a mark the
/// hub's sign-in leaves once `agy acp --login` succeeds, as Antigravity
/// keeps its own in the system keyring or where it likes).
fn credentials_file(r: &Run) -> Option<PathBuf> {
    let file = crate::agents::built_in(&r.agent)?.credentials?;
    Some(r.home().join(file))
}

/// The mark of an Antigravity space signed in with Google, in the
/// bridge's folder.
pub(crate) const GOOGLE_MARK: &str = "google";

/// Writes a file in a space's home as the space's user, so a link it put
/// there leads nowhere it may not write: `dir` (made if missing) and
/// `name` are under its home. The file is replaced whole.
pub(crate) fn write_as_space(key: &str, dir: &str, name: &str, content: &str) -> Result<()> {
    use std::io::Write as _;
    let home = paths::space_home(key);
    let mut child = sys::command_as(&paths::unix_user(key), "sh")?
        .arg("-c")
        .arg(
            "umask 077 && cd \"$1\" && mkdir -p \"$2\" && cd \"$2\" && rm -f \"$3.new\" && \
             set -C && cat > \"$3.new\" && mv -f \"$3.new\" \"$3\"",
        )
        .arg("sh")
        .arg(&home)
        .arg(dir)
        .arg(name)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("running sh as the space")?;
    child
        .stdin
        .take()
        .context("stdin")?
        .write_all(content.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "could not write {dir}/{name}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The longest root is given for at a time, and how long by default.
pub const ROOT_MAX: u64 = 72 * 3600;
pub const ROOT_DEFAULT: u64 = 8 * 3600;

/// Root to give: for a time (`secs`) or until taken back, and whether each
/// command waits for approval (`ask`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    pub secs: Option<u64>,
    pub ask: bool,
}

/// "8h" (at most 72 hours), "forever", "ask" (root on approval), or
/// "no"/"off" (None).
pub fn parse_root(v: &str) -> Result<Option<Grant>> {
    match v.trim() {
        "no" | "off" | "none" | "" => Ok(None),
        "forever" | "always" | "until-revoked" => Ok(Some(Grant {
            secs: None,
            ask: false,
        })),
        "ask" | "on-approval" | "approval" => Ok(Some(Grant {
            secs: None,
            ask: true,
        })),
        d => {
            let secs = parse_duration(d)?;
            if !(60..=ROOT_MAX).contains(&secs) {
                bail!("root is given for 1 minute to 72 hours at a time, or forever");
            }
            Ok(Some(Grant {
                secs: Some(secs),
                ask: false,
            }))
        }
    }
}

/// A space's usual login and root, by default, on a machine.
fn default_logins(h: &Host) -> (Access, Option<Grant>) {
    let tiers = h.tiers();
    let access = if tiers.contains(&Tier::User) {
        Access::User
    } else if h.setup.is_none() && h.root_login() {
        // Reached only as root: its spaces have root and nothing less.
        Access::User
    } else {
        Access::Readonly
    };
    let root = if h.setup.is_some() {
        Some(Grant {
            secs: Some(ROOT_DEFAULT),
            ask: false,
        })
    } else if h.root_login() {
        Some(Grant {
            secs: None,
            ask: false,
        })
    } else {
        None
    };
    (access, root)
}

/// What making a space did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewDone {
    pub name: String,
    /// What did not work yet (its logins, root), and why.
    pub notes: Vec<String>,
}

/// Creates a space. Claude spaces start after `login`; other agents start
/// now. On a machine set up for logins of each space's own, its logins
/// are made there (or later, when it can be reached), and root given if
/// asked for.
pub fn space_new(o: NewSpace) -> Result<NewDone> {
    let mut ctx = Ctx::open()?;
    let h = ctx.state.host(&o.host)?.clone();
    let mut agents: Vec<String> = Vec::new();
    for a in &o.agents {
        for a in a.split(',').map(str::trim).filter(|a| !a.is_empty()) {
            if !agents.iter().any(|b| b == a) {
                agents.push(a.to_string());
            }
        }
    }
    if agents.is_empty() {
        agents.push(CLAUDE.to_string());
    }
    for agent in &agents {
        check_agent(&ctx.cfg, agent)?;
    }
    if agents.len() > 1 && !o.args.is_empty() {
        bail!("extra arguments are for a space of one agent");
    }
    if let Some(a) = o.agent_args.keys().find(|a| !agents.contains(a)) {
        bail!("there are extra arguments for {a}, which the space does not have");
    }
    let (default_access, default_root) = default_logins(&h);
    let access = match o.access {
        Some(Access::Admin) => {
            bail!("a usual login is read-only or user; root is given for a time")
        }
        Some(a) => a,
        None => default_access,
    };
    if let Some(why) = h.why_not(&o.host, Want::Login(access.tier())) {
        bail!("{why}");
    }
    let root = match o.root.as_deref() {
        Some(r) => parse_root(r)?,
        None => default_root,
    };
    if let Some(g) = root {
        let want = if g.ask { Want::Ask } else { Want::Root };
        if let Some(why) = h.why_not(&o.host, want) {
            bail!("{why}");
        }
    }
    let name = o
        .name
        .unwrap_or_else(|| format!("{}-{}", o.host, agents.join("-")));
    validate_name("space", &name)?;
    if ctx.state.spaces.contains_key(&name) {
        bail!("there is already a space named {name:?}; choose another name (thorn new: --name)");
    }
    // The Claude app lists Remote Control environments by this name:
    // machine and space ("fig-claude" already says both).
    let rc_name = o
        .rc_name
        .filter(|r| !r.trim().is_empty())
        .unwrap_or_else(|| {
            if name.starts_with(&o.host) {
                name.clone()
            } else {
                format!("{}-{name}", o.host)
            }
        });
    validate_rc_name(&rc_name)?;
    if ctx.state.spaces.values().any(|s| s.rc_name == rc_name) {
        bail!("another space already uses the Remote Control name {rc_name:?}");
    }

    // The space's key is its first agent's too.
    let key = fresh_key(&ctx.state);
    let mut runs = Vec::new();
    for (i, agent) in agents.iter().enumerate() {
        let k = if i == 0 {
            key.clone()
        } else {
            fresh_key_besides(&ctx.state, &runs)
        };
        runs.push(make_run(agent, &k, &rc_name)?);
    }

    let mut notes = Vec::new();
    // One space at a time has root on a machine.
    let holder = ctx
        .state
        .root_holder(&o.host, &name, ctx.now)
        .map(str::to_string);
    let root = match (root, holder) {
        (Some(_), Some(other)) => {
            notes.push(format!(
                "no root on {}: {other} has it (one space at a time may)",
                o.host
            ));
            None
        }
        (r, _) => r,
    };
    let mut space = Space::new(&key, &agents[0], &rc_name, ctx.now);
    space.agents = runs;
    space.agents[0].args = o.args;
    for run in &mut space.agents {
        if let Some(a) = o.agent_args.get(&run.agent).filter(|a| !a.is_empty()) {
            run.args = a.clone();
        }
    }
    space.mode = if o.single { Mode::Single } else { Mode::Server };
    space.remote_control = !o.local;
    space.conversation = uuid::Uuid::new_v4().to_string();
    space.owner = o.owner.clone();
    let mut m = crate::state::Machine::new(&o.host, access);
    if h.setup.is_none() {
        m.key_id.clear();
        // On a machine not set up, root is only the state's to give.
        m.root = match root {
            Some(g) if !g.ask => Some(crate::state::Root {
                since: ctx.now,
                until: g.secs.map(|s| ctx.now + s),
                ask: false,
            }),
            _ => None,
        };
    }
    space.machines.push(m);
    let start: Vec<String> = space
        .agents
        .iter()
        .map(|r| (r.key.clone(), logged_in(r)))
        .filter(|(_, ok)| *ok)
        .map(|(k, _)| k)
        .collect();
    let all: Vec<String> = space.agents.iter().map(|r| r.key.clone()).collect();
    ctx.state.spaces.insert(name.clone(), space);
    ctx.commit()?;
    let now = ctx.now;
    drop(ctx);
    if h.setup.is_some() {
        match crate::logins::make_accounts(&o.host) {
            Ok((_, waiting)) if waiting.contains(&name) => notes.push(format!(
                "its logins on {} are not made yet (it could not be reached); blackthorn keeps trying",
                o.host
            )),
            Ok(_) => {
                if let Some(g) = root {
                    if let Err(e) =
                        crate::logins::grant(&name, &o.host, g.secs.map(|s| now + s), g.ask, false)
                    {
                        notes.push(format!("root was not given: {e:#}"));
                    }
                }
            }
            Err(e) => notes.push(format!("its logins on {} are not made yet: {e:#}", o.host)),
        }
    }
    for k in &all {
        sys::systemctl(&["enable", &paths::space_unit(k)])?;
    }
    for k in &start {
        sys::systemctl(&["start", &paths::space_unit(k)])?;
    }
    Ok(NewDone { name, notes })
}

/// An agent blackthorn can run (Codex: once installed).
fn check_agent(cfg: &Config, agent: &str) -> Result<()> {
    if !cfg.agent_exists(agent) {
        bail!(
            "no agent named {agent:?}; available: {} (add others under [agents] in {})",
            cfg.agent_names().join(", "),
            paths::CONFIG_FILE
        );
    }
    if let Some(a) = cfg.spec(agent).filter(|a| a.built_in && !a.bin.is_file()) {
        bail!(
            "{} is not installed on the hub yet: install it under Settings, or with \
             sudo thorn {} install",
            a.product,
            a.id
        );
    }
    Ok(())
}

/// A key no space or agent has, nor any Unix user or home.
fn fresh_key(state: &State) -> String {
    fresh_key_besides(state, &[])
}

fn fresh_key_besides(state: &State, also: &[Run]) -> String {
    loop {
        let k = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        let taken = state.spaces.values().any(|s| s.key == k)
            || state.runs().any(|(_, _, r)| r.key == k)
            || also.iter().any(|r| r.key == k)
            || sys::lookup_user(&paths::unix_user(&k)).is_some()
            || paths::space_home(&k).exists();
        if !taken {
            return k;
        }
    }
}

/// An agent's Unix user, home and work folder (`dir`), with its first
/// settings.
fn make_run(agent: &str, key: &str, dir: &str) -> Result<Run> {
    let r = Run::new(agent, key, dir);
    let home = r.home();
    let ids = sys::create_user(&r.user(), &home)?;
    sys::mkdir(&home, 0o700)?;
    sys::chown(&home, ids.uid, ids.gid)?;
    let workdir = r.workdir();
    sys::mkdir(&workdir, 0o755)?;
    sys::chown(&workdir, ids.uid, ids.gid)?;
    let drive = crate::agents::drive_of(agent, false);
    if drive == Drive::ClaudeTmux {
        sys::write_file(
            &home.join(".claude.json"),
            &render::initial_claude_json(workdir.to_str().context("workdir path")?),
            0o600,
            Some((ids.uid, ids.gid)),
        )?;
    }
    if drive == Drive::CodexAppServer {
        let dir = home.join(".codex");
        sys::mkdir(&dir, 0o700)?;
        sys::chown(&dir, ids.uid, ids.gid)?;
        sys::write_file(
            &dir.join("config.toml"),
            &render::initial_codex_config(workdir.to_str().context("workdir path")?),
            0o600,
            Some((ids.uid, ids.gid)),
        )?;
    }
    Ok(r)
}

/// Deletes a space. Returns where its files were archived (None if purged).
/// Its logins on machines go too (or later, if a machine cannot be
/// reached); its /srv folder stays unless `purge_data`.
pub fn space_rm(name: &str, purge: bool, purge_data: bool) -> Result<Option<PathBuf>> {
    let mut ctx = Ctx::open()?;
    let s = ctx.state.space(name)?.clone();
    for r in &s.agents {
        let _ = sys::systemctl(&["disable", "--now", &paths::space_unit(&r.key)]);
        let _ = sys::systemctl(&["stop", &paths::agent_unit(&r.key)]);
        login_cancel(&r.key);
    }
    // Its Unix users and their homes go while it is still listed: if that
    // fails (something of theirs still runs, a full disk), deleting it
    // again goes on from where this stopped. Listed no more, what was
    // left could not be named.
    let dest = Path::new(paths::ARCHIVE_DIR).join(format!("{name}-{}", s.key));
    for r in &s.agents {
        retire_run(r, if purge { None } else { Some(dest.as_path()) })?;
    }
    ctx.state.spaces.remove(name);
    crate::logins::forget(&mut ctx.state, &s.key, purge_data, None);
    let hosts: Vec<String> = ctx
        .state
        .hosts
        .iter()
        .filter(|(_, h)| h.pending.iter().any(|p| p.key() == s.key))
        .map(|(n, _)| n.clone())
        .collect();
    ctx.commit()?;
    drop(ctx);
    for h in &hosts {
        let _ = crate::logins::do_pending(h);
    }
    if hosts.is_empty() {
        let _ = keys::remove_space(&s.key, None);
    }
    // Its secrets' values; the machines lose theirs with its logins.
    crate::secrets::forget(&s.key);
    // Its activity log goes with it: into the archive, or away.
    for key in std::iter::once(&s.key).chain(s.agents.iter().map(|r| &r.key)) {
        let log = paths::activity_file(key);
        if !log.exists() {
            continue;
        }
        if !purge && dest.is_dir() {
            // Another file system, as a rule (/var/log to /var/lib).
            let kept = dest.join(format!("activity-{key}.log"));
            if std::fs::copy(&log, &kept).is_err() {
                continue;
            }
        }
        let _ = std::fs::remove_file(&log);
    }
    Ok((!purge && dest.exists()).then_some(dest))
}

/// An agent's Unix user goes; its home is deleted (`archive` None) or
/// moved into `archive`, named after the agent. Whether it was kept.
fn retire_run(r: &Run, archive: Option<&Path>) -> Result<bool> {
    let home = r.home();
    sys::delete_user(&r.user())?;
    let _ = std::fs::remove_file(paths::launch_file(&r.key));
    let Some(archive) = archive else {
        if home.exists() {
            std::fs::remove_dir_all(&home)
                .with_context(|| format!("removing {}", home.display()))?;
        }
        return Ok(false);
    };
    if !home.exists() {
        return Ok(false);
    }
    // The uid is free again; keep the files, but owned by root, so a future
    // agent that gets the same uid cannot read them.
    sys::mkdir(Path::new(paths::ARCHIVE_DIR), 0o700)?;
    sys::mkdir(archive, 0o700)?;
    sys::run(
        "chown",
        &[
            "-R",
            "--no-dereference",
            "root:root",
            home.to_str().context("path")?,
        ],
    )?;
    let mut dest = archive.join(&r.agent);
    if dest.exists() {
        dest = archive.join(format!("{}-{}", r.agent, r.key));
    }
    std::fs::rename(&home, &dest)?;
    Ok(true)
}

/// Adds an agent to a space: a Unix user of its own here, working on the
/// space's machines as the space does. It starts once signed in (an agent
/// blackthorn does not sign in starts now).
pub fn agent_add(name: &str, agent: &str) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let agent = agent.trim();
    check_agent(&ctx.cfg, agent)?;
    let s = ctx.state.space(name)?.clone();
    if s.has(agent) {
        bail!("{name} runs {agent} already");
    }
    let key = fresh_key(&ctx.state);
    let r = make_run(agent, &key, &s.rc_name)?;
    let start = logged_in(&r);
    ctx.state
        .spaces
        .get_mut(name)
        .expect("checked")
        .agents
        .push(r.clone());
    ctx.commit()?;
    drop(ctx);
    sys::systemctl(&["enable", &paths::space_unit(&r.key)])?;
    if start {
        sys::systemctl(&["start", &paths::space_unit(&r.key)])?;
        return Ok(format!("{name} runs {agent} too"));
    }
    Ok(format!(
        "{name} runs {agent} too, once signed in (thorn login {name} --agent {agent})"
    ))
}

/// Takes an agent from a space (which keeps at least one). Its home (its
/// sign-in and chats) is archived, or deleted with `purge`.
pub fn agent_rm(name: &str, agent: &str, purge: bool) -> Result<Option<PathBuf>> {
    let mut ctx = Ctx::open()?;
    let s = ctx.state.space(name)?.clone();
    let Some(r) = s.run(agent).cloned() else {
        bail!("{name} runs no {agent} (its agents: {})", s.agents_text());
    };
    if s.agents.len() == 1 {
        bail!("{agent} is {name}'s only agent; remove the space instead (thorn rm {name})");
    }
    let _ = sys::systemctl(&["disable", "--now", &paths::space_unit(&r.key)]);
    let _ = sys::systemctl(&["stop", &paths::agent_unit(&r.key)]);
    login_cancel(&r.key);
    // Its user and home go while it is still listed, as in `space_rm`.
    let dest = Path::new(paths::ARCHIVE_DIR).join(format!("{name}-{}", s.key));
    let kept = retire_run(&r, if purge { None } else { Some(dest.as_path()) })?;
    ctx.state
        .spaces
        .get_mut(name)
        .expect("checked")
        .agents
        .retain(|x| x.key != r.key);
    ctx.commit()?;
    Ok(kept.then_some(dest))
}

/// The default Remote Control name of a space on a machine.
pub fn default_rc_name(host: &str, space: &str) -> String {
    if space.starts_with(host) {
        space.to_string()
    } else {
        format!("{host}-{space}")
    }
}

/// How Claude Code names a project's folder under ~/.claude/projects.
pub(crate) fn project_dir_name(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Renames a space (`new` may equal `old`), and/or its Remote Control name
/// (`rc_name`; by default it follows the space's name if it was the
/// default). A new Remote Control name moves the work folder, which the
/// Claude app names the environment after, and Claude Code's records of
/// it, so the chats stay. Returns whether the space was restarted.
pub fn space_rename(old: &str, new: &str, rc_name: Option<String>) -> Result<bool> {
    let mut ctx = Ctx::open()?;
    validate_name("space", new)?;
    if new != old && ctx.state.spaces.contains_key(new) {
        bail!("there is already a space named {new:?}");
    }
    let mut s = ctx.state.space(old)?.clone();
    let old_rc = s.rc_name.clone();
    if let Some(rc) = rc_name.filter(|r| !r.trim().is_empty()) {
        s.rc_name = rc.trim().to_string();
    } else if s.rc_name == old
        || s.hosts()
            .iter()
            .any(|h| s.rc_name == default_rc_name(h, old))
    {
        let first = s.hosts().first().map(|h| h.to_string()).unwrap_or_default();
        s.rc_name = default_rc_name(&first, new);
    }
    validate_rc_name(&s.rc_name)?;
    if ctx
        .state
        .spaces
        .iter()
        .any(|(n, o)| n != old && o.rc_name == s.rc_name)
    {
        bail!(
            "another space already uses the Remote Control name {:?}",
            s.rc_name
        );
    }
    if new == old && s.rc_name == old_rc {
        return Ok(false);
    }
    // Claude's work folder is named after it (the Claude app shows the
    // folder's name); other agents' keep theirs.
    let claude = s.run(CLAUDE).cloned();
    let unit = claude.as_ref().map(|r| paths::space_unit(&r.key));
    let was_running = unit
        .as_ref()
        .is_some_and(|u| sys::unit_state(u) == "active");
    let move_dir = claude
        .as_ref()
        .is_some_and(|r| s.rc_name != old_rc && r.dir != s.rc_name);
    if let (true, Some(r), Some(unit)) = (move_dir, &claude, &unit) {
        if was_running {
            sys::systemctl(&["stop", unit])?;
        }
        move_workdir(r, &s.rc_name)?;
        let dir = s.rc_name.clone();
        if let Some(r) = s.run_mut(CLAUDE) {
            r.dir = dir;
        }
    }
    ctx.state.spaces.remove(old);
    ctx.state.spaces.insert(new.to_string(), s.clone());
    ctx.commit()?;
    drop(ctx);
    let Some(unit) = unit else {
        return Ok(false);
    };
    if move_dir && was_running {
        sys::systemctl(&["start", &unit])?;
        return Ok(true);
    }
    if s.rc_name != old_rc && was_running {
        sys::systemctl(&["restart", &unit])?;
        return Ok(true);
    }
    Ok(false)
}

/// Renames a space's work folder to `dir`, with Claude Code's project
/// folder for it (its chats) and its trust of the folder. Root acts inside
/// the space's home: it only renames entries there, and refuses links.
fn move_workdir(s: &Run, dir: &str) -> Result<()> {
    let home = s.home();
    let from = s.workdir();
    let to = home.join(dir);
    let is_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if std::fs::symlink_metadata(&to).is_ok() {
        bail!("{} already exists in the space's home", to.display());
    }
    if is_dir(&from) {
        std::fs::rename(&from, &to)?;
    } else {
        let ids =
            sys::lookup_user(&paths::unix_user(&s.key)).context("the space user is missing")?;
        sys::mkdir(&to, 0o755)?;
        sys::chown(&to, ids.uid, ids.gid)?;
    }
    let projects = home.join(".claude/projects");
    let (pf, pt) = (
        projects.join(project_dir_name(&from)),
        projects.join(project_dir_name(&to)),
    );
    if is_dir(&projects) && is_dir(&pf) && std::fs::symlink_metadata(&pt).is_err() {
        std::fs::rename(&pf, &pt)?;
    }
    trust_folder(s, &to)
}

/// Marks a folder as trusted in the space's ~/.claude.json, so Claude Code
/// starts there without asking.
fn trust_folder(s: &Run, dir: &Path) -> Result<()> {
    use std::io::Read;
    let path = paths::space_home(&s.key).join(".claude.json");
    let uid = space_uid(&s.key)?;
    let mut text = String::new();
    // The space's file: not a link, a FIFO (which would hang this) or
    // another's, and read only so far.
    if std::fs::symlink_metadata(&path).is_ok() {
        sys::open_own(&path, uid)?
            .take(16 << 20)
            .read_to_string(&mut text)?;
    }
    let mut v: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({}));
    if !v.is_object() {
        v = serde_json::json!({});
    }
    let key = dir.to_string_lossy().to_string();
    let projects = v
        .as_object_mut()
        .expect("object")
        .entry("projects")
        .or_insert_with(|| serde_json::json!({}));
    if !projects.is_object() {
        *projects = serde_json::json!({});
    }
    let entry = projects
        .as_object_mut()
        .expect("object")
        .entry(key)
        .or_insert_with(|| serde_json::json!({}));
    if !entry.is_object() {
        *entry = serde_json::json!({});
    }
    entry["hasTrustDialogAccepted"] = serde_json::json!(true);
    let gid = sys::lookup_user(&paths::unix_user(&s.key))
        .map(|u| u.gid)
        .unwrap_or(uid);
    sys::write_file(
        &path,
        &serde_json::to_string_pretty(&v)?,
        0o600,
        Some((uid, gid)),
    )
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Start,
    Stop,
    Restart,
}

impl Action {
    pub fn done(self) -> &'static str {
        match self {
            Action::Start => "started",
            Action::Stop => "stopped",
            Action::Restart => "restarted",
        }
    }
}

/// Starts, stops or restarts spaces (all of them if `names` is empty),
/// each of their agents or only `agent`. Returns one line per agent.
pub fn space_control(action: Action, names: &[String], agent: Option<&str>) -> Result<Vec<String>> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let targets: Vec<(String, Space)> = if names.is_empty() {
        state
            .spaces
            .iter()
            .map(|(n, s)| (n.clone(), s.clone()))
            .collect()
    } else {
        names
            .iter()
            .map(|n| state.space(n).map(|s| (n.clone(), s.clone())))
            .collect::<Result<_>>()?
    };
    let mut out = Vec::new();
    for (name, s) in targets {
        let runs: Vec<&Run> = match agent.filter(|a| !a.is_empty()) {
            Some(a) => vec![s.pick(Some(a))?],
            None => s.agents.iter().collect(),
        };
        for r in runs {
            let label = if s.agents.len() > 1 {
                format!("{name} ({})", r.agent)
            } else {
                name.clone()
            };
            if action != Action::Stop && !logged_in(r) {
                out.push(format!(
                    "{label}: not signed in yet (thorn login {name}{})",
                    if s.agents.len() > 1 {
                        format!(" --agent {}", r.agent)
                    } else {
                        String::new()
                    }
                ));
                continue;
            }
            if action == Action::Stop {
                sys::systemctl(&["stop", &paths::space_unit(&r.key)])?;
                out.push(format!("{label}: stopped"));
                continue;
            }
            run_unit(r, action == Action::Restart)?;
            out.push(format!("{label}: {}", action.done()));
        }
    }
    Ok(out)
}

/// Starts (or restarts) an agent, and has it start at boot.
pub fn run_unit(r: &Run, restart: bool) -> Result<()> {
    let unit = paths::space_unit(&r.key);
    sys::systemctl(&["enable", &unit])?;
    sys::systemctl(&[if restart { "restart" } else { "start" }, &unit])
}

/// After signing in: start the agent.
pub fn start_after_login(name: &str, agent: &str) -> Result<bool> {
    let (_, state) = ctx::read_only()?;
    let r = state.space(name)?.pick(Some(agent))?.clone();
    run_unit(&r, true)?;
    Ok(true)
}

/// The machine of a space an operation is about: `host`, or its only one.
pub fn which_machine(s: &Space, name: &str, host: Option<&str>) -> Result<String> {
    match host.map(str::trim).filter(|h| !h.is_empty()) {
        Some(h) if s.on(h) => Ok(h.to_string()),
        Some(h) => bail!(
            "{name} does not work on {h}; it works on {}",
            s.hosts_text()
        ),
        None => match s.machines.as_slice() {
            [one] => Ok(one.host.clone()),
            [] => bail!("{name} works on no machine yet (thorn connect {name} HOST)"),
            _ => bail!(
                "{name} works on {}: say which (--host HOST)",
                s.hosts_text()
            ),
        },
    }
}

/// Whether a machine offers a usual login, for spaces.
fn check_access(host: &str, h: &Host, access: Access) -> Result<()> {
    if access == Access::Admin {
        bail!("a usual login is read-only or user; root is given for a time (thorn root)");
    }
    if let Some(why) = h.why_not(host, Want::Login(access.tier())) {
        bail!("{why}");
    }
    Ok(())
}

/// Sets a space's usual login on one of its machines: read-only or user.
/// It applies at once: its open SSH connections close; the space and its
/// chats go on. While it has root there, the change shows when root ends.
pub fn space_login(name: &str, host: Option<&str>, access: Access) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let s = ctx.state.space(name)?.clone();
    let host = which_machine(&s, name, host)?;
    let h = ctx.state.host(&host)?.clone();
    check_access(&host, &h, access)?;
    let m = s.machine(&host).expect("checked");
    if m.access == access {
        return Ok(format!("{name} already logs in to {host} as {access}"));
    }
    let rooted = m.tier(ctx.now) == Tier::Root;
    ctx.state
        .spaces
        .get_mut(name)
        .and_then(|sp| sp.machine_mut(&host))
        .expect("checked")
        .access = access;
    ctx.commit()?;
    drop(ctx);
    if rooted {
        return Ok(format!(
            "{name} logs in to {host} as {access} once its root there ends"
        ));
    }
    crate::logins::close_connections(&s);
    Ok(format!("{name} now logs in to {host} as {access}"))
}

/// Gives a space root on one of its machines (for a time, until taken
/// back, or on approval), or (None) takes it back. One space at a time has
/// root on a machine: `take` takes it from the one that has it. Returns
/// what happened.
pub fn space_root(
    name: &str,
    host: Option<&str>,
    root: Option<Grant>,
    take: bool,
) -> Result<String> {
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?.clone();
    let host = which_machine(&s, name, host)?;
    drop(state);
    let Some(Grant { secs, ask }) = root else {
        return Ok(if crate::logins::revoke(name, &host)? {
            format!("{name} has no root on {host} any more")
        } else {
            format!("{name} had no root on {host}")
        });
    };
    if let Some(x) = secs {
        if !(60..=ROOT_MAX).contains(&x) {
            bail!("root is given for 1 minute to 72 hours at a time, or forever");
        }
    }
    let t = now();
    crate::logins::grant(name, &host, secs.map(|x| t + x), ask, take)?;
    Ok(if ask {
        format!(
            "{name} logs in to {host} as its user; each command it wants as root waits for your \
             approval (Approvals, or thorn approvals)"
        )
    } else {
        match secs {
            Some(x) => format!("{name} has root on {host} until {} UTC", rfc3339(t + x)),
            None => format!("{name} has root on {host} until taken back"),
        }
    })
}

/// Lets a space work on one more machine, with a usual login there
/// (default: read-only). Its logins there are made now (or when the
/// machine can be reached).
pub fn space_connect(name: &str, host: &str, access: Option<Access>) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let s = ctx.state.space(name)?.clone();
    let h = ctx.state.host(host)?.clone();
    if s.on(host) {
        bail!("{name} already works on {host}");
    }
    let access = access.unwrap_or(Access::Readonly);
    check_access(host, &h, access)?;
    let mut m = crate::state::Machine::new(host, access);
    // A machine not set up: its own logins, no key of the space's.
    if h.setup.is_none() {
        m.key_id.clear();
    }
    ctx.state
        .spaces
        .get_mut(name)
        .expect("checked")
        .machines
        .push(m);
    ctx.commit()?;
    drop(ctx);
    let mut msg = format!("{name} now works on {host} too, as {access}");
    if h.setup.is_some() {
        match crate::logins::make_accounts(host) {
            Ok((_, waiting)) if waiting.iter().any(|w| w == name) => msg.push_str(&format!(
                "; its logins there are not made yet ({host} could not be reached): blackthorn keeps trying"
            )),
            Ok(_) => {}
            Err(e) => msg.push_str(&format!("; its logins there are not made yet: {e:#}")),
        }
    }
    Ok(msg)
}

/// Takes a machine from a space: its root and logins there go (its /srv
/// folder stays), now or when the machine can be reached. A space keeps at
/// least one machine.
pub fn space_disconnect(name: &str, host: &str) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let s = ctx.state.space(name)?.clone();
    let Some(m) = s.machine(host).cloned() else {
        bail!("{name} does not work on {host}");
    };
    if s.machines.len() == 1 {
        bail!("{host} is {name}'s only machine; remove the space instead (thorn rm {name})");
    }
    ctx.state
        .spaces
        .get_mut(name)
        .expect("checked")
        .machines
        .retain(|x| x.host != host);
    crate::logins::forget(&mut ctx.state, &s.key, false, Some(host));
    ctx.commit()?;
    drop(ctx);
    crate::logins::close_connections(&s);
    let _ = crate::logins::do_pending(host);
    if !m.key_id.is_empty() {
        let _ = keys::remove_space(&s.key, Some(&m.key_id));
    }
    Ok(format!("{name} no longer works on {host}"))
}

/// The text on the space's terminal right now.
pub fn space_screen(name: &str, agent: Option<&str>) -> Result<String> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?.pick(agent)?;
    let sock = paths::tmux_socket(&s.key);
    if !sock.exists() {
        bail!("space {name} is not running");
    }
    capture(&s.key, &sock)
}

/// The text on a tmux pane of the space with this key (its own server, or
/// its sign-in's). As the space's user: see sys::command_as.
fn capture(key: &str, sock: &Path) -> Result<String> {
    sys::output_as(
        &paths::unix_user(key),
        "tmux",
        &[
            "-S",
            sock.to_str().context("socket path")?,
            "capture-pane",
            "-p",
            "-J",
            "-t",
            "main",
        ],
    )
}

/// Keys the web UI may send to a space's terminal.
pub const SPECIAL_KEYS: &[&str] = &["Enter", "Escape", "C-c", "Up", "Down", "Tab", "BSpace"];

/// Types text (followed by Enter if `enter`), or presses one special key.
pub fn space_send(
    name: &str,
    agent: Option<&str>,
    text: Option<&str>,
    key: Option<&str>,
    enter: bool,
) -> Result<()> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?.pick(agent)?;
    let sock = paths::tmux_socket(&s.key);
    if !sock.exists() {
        bail!("space {name} is not running");
    }
    send_keys(&s.key, &sock, text, key, enter)
}

fn send_keys(
    space: &str,
    sock: &Path,
    text: Option<&str>,
    key: Option<&str>,
    enter: bool,
) -> Result<()> {
    let user = paths::unix_user(space);
    let sock = sock.to_str().context("socket path")?;
    if let Some(t) = text {
        if t.len() > 4096 || t.chars().any(|c| c.is_control()) {
            bail!("text must be one line without control characters");
        }
        if !t.is_empty() {
            sys::run_as(
                &user,
                "tmux",
                &["-S", sock, "send-keys", "-t", "main", "-l", t],
            )?;
        }
    }
    if let Some(k) = key {
        if !SPECIAL_KEYS.contains(&k) {
            bail!("key {k:?} is not one of {}", SPECIAL_KEYS.join(", "));
        }
        sys::run_as(&user, "tmux", &["-S", sock, "send-keys", "-t", "main", k])?;
    }
    if enter {
        sys::run_as(
            &user,
            "tmux",
            &["-S", sock, "send-keys", "-t", "main", "Enter"],
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------- chats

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
fn head_and_tail(path: &Path, len: u64, uid: u32) -> String {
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

fn user_text(c: &serde_json::Value) -> Option<String> {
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

pub(crate) fn main_conversation(s: &Space) -> Option<&str> {
    (s.has(CLAUDE) && (s.mode == Mode::Single || !s.remote_control))
        .then_some(s.conversation.as_str())
}

pub fn chat_list(name: &str) -> Result<Vec<Chat>> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?;
    let r = claude_of(name, s)?;
    let main = main_conversation(s);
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
fn recently_used(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|e| e < Duration::from_secs(600))
}

/// The chats Claude Code is running in a space, from the list it keeps of
/// its live processes (~/.claude/sessions/<pid>.json). None: no such list
/// (an older Claude Code).
fn live_chats(key: &str) -> Option<Vec<String>> {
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
fn session_of(text: &str) -> Option<String> {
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
    if main_conversation(s) == Some(id)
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

fn check_chat_name(title: &str) -> Result<&str> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 100 || title.chars().any(char::is_control) {
        bail!("a chat name is 1 to 100 characters on one line");
    }
    Ok(title)
}

/// The name Claude Code is given for a new chat the hub starts: its id's
/// start, so it can be told apart in the Claude app, and the name.
fn claude_name(id: &str, title: &str) -> String {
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
    let r = claude_of(name, s)?;
    let (id, path) = find_chat(&r.key, id)?;
    if main_conversation(s) == Some(id.as_str()) {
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
    let r = claude_of(name, s)?;
    let (id, _) = find_chat(&r.key, id)?;
    if main_conversation(s) == Some(id.as_str()) {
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
fn open_window(
    name: &str,
    s: &Space,
    cfg: &Config,
    id: Option<&str>,
    title: Option<&str>,
) -> Result<ChatOpened> {
    let r = claude_of(name, s)?;
    let sock = paths::tmux_socket(&r.key);
    if !sock.exists() || sys::unit_state(&paths::space_unit(&r.key)) != "active" {
        bail!("Claude in space {name} is not running; start it first");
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
pub fn chat_open(name: &str, id: Option<&str>, title: Option<&str>) -> Result<ChatOpened> {
    let title = title.map(str::trim).filter(|t| !t.is_empty());
    if let Some(t) = title {
        check_chat_name(t)?;
    }
    let title = title.filter(|_| id.is_none());
    let mut ctx = Ctx::open()?;
    let s = ctx.state.space(name)?.clone();
    let r = claude_of(name, &s)?.clone();
    if main_conversation(&s).is_none() {
        let cfg = ctx.cfg.clone();
        drop(ctx);
        return open_window(name, &s, &cfg, id, title);
    }
    let id = match id {
        None => uuid::Uuid::new_v4().to_string(),
        Some(i) => find_chat(&r.key, i)?.0,
    };
    if id == s.conversation {
        return Ok(ChatOpened {
            id,
            restarted: false,
            window: false,
        });
    }
    let sp = ctx.state.spaces.get_mut(name).expect("checked");
    sp.conversation = id.clone();
    sp.title = title.map(|t| claude_name(&id, t));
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

// ---------------------------------------------------------------- updates

pub const RELEASES: &str = "https://github.com/frakw/blackthorn/releases";
pub const UPDATE_UNIT: &str = "blackthorn-update.service";

/// An update is running. Its unit is transient (systemd-run): once it is
/// done its file is gone, and asking systemctl about it by name then logs
/// "Failed to open /run/systemd/transient/..." every time (the web UI asks
/// often), so it is asked about only while its file is there.
pub fn update_running() -> bool {
    Path::new("/run/systemd/transient")
        .join(UPDATE_UNIT)
        .exists()
        && matches!(
            sys::unit_state(UPDATE_UNIT).as_str(),
            "active" | "activating"
        )
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: Option<String>,
    pub newer: bool,
    /// The release page of `latest`.
    pub url: Option<String>,
    pub error: Option<String>,
    /// An update is running right now.
    pub running: bool,
}

/// "v0.4.1" -> (0, 4, 1). Pre-releases and anything else: None.
pub fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut it = v.trim().strip_prefix('v').unwrap_or(v.trim()).split('.');
    let mut n = || -> Option<u64> {
        let p = it.next()?;
        (!p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            .then(|| p.parse().ok())
            .flatten()
    };
    let v = (n()?, n()?, n()?);
    it.next().is_none().then_some(v)
}

/// The tag GitHub redirects releases/latest to.
fn parse_release_tag(redirect: &str) -> Option<String> {
    let tag = redirect.trim().rsplit_once("/releases/tag/")?.1;
    (tag.starts_with('v') && parse_version(tag).is_some()).then(|| tag.to_string())
}

pub fn latest_release() -> Result<String> {
    let out = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "15",
            "--proto",
            "=https",
            "-o",
            "/dev/null",
            "-w",
            "%{redirect_url}",
            &format!("{RELEASES}/latest"),
        ])
        .output()
        .context("running curl")?;
    if !out.status.success() {
        bail!(
            "could not reach GitHub: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parse_release_tag(&String::from_utf8_lossy(&out.stdout))
        .context("GitHub did not name a latest release")
}

pub fn update_check() -> UpdateInfo {
    let current = env!("CARGO_PKG_VERSION").to_string();
    let running = update_running();
    match latest_release() {
        Ok(tag) => UpdateInfo {
            newer: parse_version(&tag) > parse_version(&current),
            url: Some(format!("{RELEASES}/tag/{tag}")),
            latest: Some(tag),
            current,
            error: None,
            running,
        },
        Err(e) => UpdateInfo {
            current,
            error: Some(format!("{e:#}")),
            running,
            ..Default::default()
        },
    }
}

/// Starts the installer of the latest release in its own systemd unit (it
/// restarts the API and the web UI as it goes). Returns the tag.
pub fn update_start() -> Result<String> {
    sys::require_root()?;
    let info = update_check();
    if info.running {
        bail!("an update is already running (journalctl -u {UPDATE_UNIT})");
    }
    if let Some(e) = info.error {
        bail!(e);
    }
    let tag = info.latest.context("no release found")?;
    if !info.newer {
        bail!("already at the latest release ({tag})");
    }
    // `tag` passed parse_version: v and digits and dots only.
    let script = format!(
        "set -e; f=$(mktemp); trap 'rm -f \"$f\"' EXIT; \
         curl -fsSL --proto '=https' -o \"$f\" {RELEASES}/download/{tag}/install.sh; \
         how=; sh \"$f\" --version {tag} --no-claude </dev/null || how=--failed; \
         {} _updated --from {} $how",
        paths::THORN_BIN,
        env!("CARGO_PKG_VERSION")
    );
    sys::run(
        "systemd-run",
        &[
            "--unit",
            UPDATE_UNIT,
            "--collect",
            "--quiet",
            "--description",
            "blackthorn: update",
            "/bin/sh",
            "-c",
            &script,
        ],
    )?;
    Ok(tag)
}

// ---------------------------------------------------------------- tailscale

/// Installs Tailscale, or signs the hub in, started from the hub.
pub const TAILSCALE_UNIT: &str = "blackthorn-tailscale.service";
/// Tailscale's own web interface (`tailscale set --webclient`), on the
/// hub's tailnet addresses.
pub const TAILSCALE_WEB_PORT: u16 = 5252;
const TAILSCALE_INSTALLER: &str = "https://tailscale.com/install.sh";

/// Tailscale on the hub, for the web UI.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TailscaleView {
    pub installed: bool,
    pub version: Option<String>,
    /// tailscaled's state: "Running", "NeedsLogin", "Stopped", "Starting",
    /// "NeedsMachineAuth", "NoState"; empty if it does not answer.
    pub state: String,
    /// Where to sign in, while it waits for that.
    pub auth_url: Option<String>,
    /// The hub's name on the tailnet.
    pub name: Option<String>,
    pub ips: Vec<IpAddr>,
    pub tailnet: Option<String>,
    /// "Tailscale", or the host name of your own coordination server.
    pub control: Option<String>,
    pub peers: usize,
    pub online: usize,
    /// Its web interface is on.
    pub web_client: bool,
    /// What blackthorn started for it and is still running.
    pub busy: Option<String>,
    /// The last lines that wrote.
    pub log: Vec<String>,
}

impl TailscaleView {
    /// Tailscale's web interface, if it is on: on the hub's first tailnet
    /// address.
    pub fn web_url(&self) -> Option<String> {
        if !self.web_client {
            return None;
        }
        let ip = self.ips.iter().find(|i| i.is_ipv4()).or(self.ips.first())?;
        Some(match ip {
            IpAddr::V4(v) => format!("http://{v}:{TAILSCALE_WEB_PORT}/"),
            IpAddr::V6(v) => format!("http://[{v}]:{TAILSCALE_WEB_PORT}/"),
        })
    }

    /// The admin console, with Tailscale's own coordination server.
    pub fn console_url(&self) -> Option<&'static str> {
        (self.control.as_deref() == Some("Tailscale"))
            .then_some("https://login.tailscale.com/admin/machines")
    }
}

pub fn tailscale_view() -> TailscaleView {
    let version = sys::output("tailscale", &["version"])
        .ok()
        .and_then(|v| v.lines().next().map(|l| l.trim().to_string()));
    let mut v = TailscaleView {
        installed: version.is_some(),
        version,
        ..Default::default()
    };
    let unit = sys::unit_state(TAILSCALE_UNIT);
    if matches!(unit.as_str(), "active" | "activating") {
        v.busy = sys::output(
            "systemctl",
            &["show", "--property=Description", "--value", TAILSCALE_UNIT],
        )
        .ok()
        .map(|d| d.trim().trim_start_matches("blackthorn: ").to_string());
    }
    v.log = sys::output(
        "journalctl",
        &[
            "--unit",
            TAILSCALE_UNIT,
            "--lines",
            "8",
            "--no-pager",
            "--output",
            "cat",
            "--since",
            "-1h",
        ],
    )
    .map(|o| o.lines().map(String::from).collect())
    .unwrap_or_default();
    if !v.installed {
        return v;
    }
    if let Ok(out) = sys::output("tailscale", &["status", "--json"]) {
        read_tailscale_status(&mut v, &out);
    }
    if let Ok(prefs) = sys::output("tailscale", &["debug", "prefs"]) {
        v.control = control_name(&prefs);
        v.web_client = web_client_on(&prefs);
    }
    v
}

fn web_client_on(prefs: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(prefs)
        .ok()
        .and_then(|p| p["RunWebClient"].as_bool())
        .unwrap_or(false)
}

/// Whether Tailscale's web interface is on (false without Tailscale). The
/// firewall closes its port otherwise.
pub fn tailscale_web_client() -> bool {
    sys::output("tailscale", &["debug", "prefs"]).is_ok_and(|p| web_client_on(&p))
}

/// Fills in what `tailscale status --json` says.
fn read_tailscale_status(v: &mut TailscaleView, json: &str) {
    let Ok(j) = serde_json::from_str::<serde_json::Value>(json) else {
        return;
    };
    let text = |x: &serde_json::Value| x.as_str().filter(|s| !s.is_empty()).map(String::from);
    v.state = text(&j["BackendState"]).unwrap_or_default();
    v.auth_url = text(&j["AuthURL"]);
    v.name = text(&j["Self"]["DNSName"]).map(|n| n.trim_end_matches('.').to_string());
    v.ips = j["Self"]["TailscaleIPs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i.as_str()?.parse().ok())
        .collect();
    v.tailnet = text(&j["CurrentTailnet"]["Name"]);
    if let Some(peers) = j["Peer"].as_object() {
        v.peers = peers.len();
        v.online = peers
            .values()
            .filter(|p| p["Online"].as_bool() == Some(true))
            .count();
    }
}

/// Runs a script for Tailscale in its own unit, so it outlives the
/// request and its output can be shown.
fn tailscale_job(what: &str, script: &str) -> Result<()> {
    if matches!(
        sys::unit_state(TAILSCALE_UNIT).as_str(),
        "active" | "activating"
    ) {
        bail!("blackthorn is already working on Tailscale (journalctl -u {TAILSCALE_UNIT})");
    }
    // A finished run of the unit is cleared first.
    let _ = sys::systemctl(&["reset-failed", TAILSCALE_UNIT]);
    sys::run(
        "systemd-run",
        &[
            "--unit",
            TAILSCALE_UNIT,
            "--collect",
            "--quiet",
            "--description",
            &format!("blackthorn: {what}"),
            "/bin/sh",
            "-c",
            script,
        ],
    )
}

/// Installs Tailscale with its own installer (its package repository, for
/// this system), and starts it.
pub fn tailscale_install() -> Result<String> {
    sys::require_root()?;
    if tailscale_view().installed {
        bail!("Tailscale is installed already");
    }
    tailscale_job(
        "installing Tailscale",
        &format!(
            "set -e; f=$(mktemp); trap 'rm -f \"$f\"' EXIT; \
             curl -fsSL --proto '=https' -o \"$f\" {TAILSCALE_INSTALLER}; sh \"$f\" </dev/null; \
             systemctl enable --now tailscaled; echo 'Tailscale is installed: sign in next.'"
        ),
    )?;
    Ok("installing Tailscale".into())
}

/// Signs the hub in to Tailscale (its own coordination server): the sign-in
/// link shows on the Settings page. The hub keeps its own DNS settings.
pub fn tailscale_up() -> Result<String> {
    sys::require_root()?;
    let v = tailscale_view();
    if !v.installed {
        bail!("Tailscale is not installed");
    }
    if v.state == "Running" {
        bail!("the hub is on a tailnet already");
    }
    tailscale_job(
        "signing in to Tailscale",
        "tailscale up --accept-dns=false && echo 'Signed in: the hub is on the tailnet.'",
    )?;
    Ok("signing in: the sign-in link shows here in a moment".into())
}

/// Turns Tailscale's web interface on or off. Only the addresses allowed to
/// manage the hub reach it (inbound.admin_from).
pub fn tailscale_web(on: bool) -> Result<String> {
    sys::require_root()?;
    if !tailscale_view().installed {
        bail!("Tailscale is not installed");
    }
    sys::run("tailscale", &["set", &format!("--webclient={on}")])?;
    // Its port opens and closes with it, in the hub's firewall too.
    let (cfg, state) = ctx::read_only()?;
    crate::apply::firewall_rules(&cfg, &state, crate::state::now(), true)?;
    Ok(if on {
        format!("Tailscale's web interface is on, at port {TAILSCALE_WEB_PORT} of the hub's tailnet address")
    } else {
        "Tailscale's web interface is off".into()
    })
}

// ---------------------------------------------------------------- tailnet

/// A device on the hub's tailnet, from `tailscale status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Peer {
    pub name: String,
    pub ips: Vec<IpAddr>,
    pub online: bool,
    pub os: String,
    /// The hub itself.
    pub hub: bool,
}

pub fn tailnet_peers() -> Vec<Peer> {
    let Ok(out) = Command::new("tailscale")
        .args(["status", "--json"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_tailscale_status(&String::from_utf8_lossy(&out.stdout))
}

fn parse_tailscale_status(s: &str) -> Vec<Peer> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(s) else {
        return Vec::new();
    };
    let peer = |p: &serde_json::Value, hub: bool| -> Option<Peer> {
        let name = p["HostName"]
            .as_str()
            .filter(|n| !n.is_empty())
            .or_else(|| p["DNSName"].as_str()?.split('.').next())?
            .to_string();
        let ips: Vec<IpAddr> = p["TailscaleIPs"]
            .as_array()?
            .iter()
            .filter_map(|x| x.as_str()?.parse().ok())
            .collect();
        Some(Peer {
            name,
            ips,
            online: hub || p["Online"].as_bool().unwrap_or(false),
            os: p["OS"].as_str().unwrap_or("").to_string(),
            hub,
        })
    };
    let mut out: Vec<Peer> = v["Peer"]
        .as_object()
        .map(|m| m.values().filter_map(|p| peer(p, false)).collect())
        .unwrap_or_default();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(me) = peer(&v["Self"], true) {
        out.insert(0, me);
    }
    out
}

// ---------------------------------------------------------------- sign-in

/// A sign-in started for a space: the page to open, and for Codex the
/// one-time code to type there (Claude's page shows a code to paste back
/// instead).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LoginStarted {
    pub url: String,
    #[serde(default)]
    pub code: Option<String>,
}

/// Starts the agent's sign-in for a space in the background: `claude auth
/// login`, or `codex login --device-auth`. Finish with `login_finish`.
pub fn login_start(name: &str, agent: Option<&str>) -> Result<LoginStarted> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    let s = state.space(name)?.pick(agent)?.clone();
    let how = cfg.spec(&s.agent).map(|a| a.sign_in).unwrap_or_default();
    if how == SignIn::DeviceCode {
        return codex_login_start(&cfg, &s);
    }
    if how == SignIn::GoogleLink {
        return antigravity_login_start(&cfg, &s);
    }
    if how != SignIn::ClaudeLink {
        bail!(
            "space {name} runs {}, which signs in on its own terminal",
            s.agent
        );
    }
    login_cancel(&s.key);
    let user = paths::unix_user(&s.key);
    let ids = sys::lookup_user(&user).with_context(|| format!("user {user} is missing"))?;
    let sock = paths::login_socket(&s.key);
    let dir = sock.parent().expect("socket has a directory");
    sys::mkdir(Path::new("/run/blackthorn-login"), 0o755)?;
    sys::mkdir(dir, 0o700)?;
    sys::chown(dir, ids.uid, ids.gid)?;
    let home = paths::space_home(&s.key);
    // The space may have a tmux server of its own at the socket, which
    // would never let this finish.
    let status = Command::new("timeout")
        .args(["-k", "2", "30", "runuser", "-u", &user, "--", "env"])
        .arg(format!("HOME={}", home.display()))
        .arg("DISABLE_AUTOUPDATER=1")
        .arg("tmux")
        .arg("-S")
        .arg(&sock)
        .args(["new-session", "-d", "-s", "main", "-x", "500", "-y", "50"])
        .arg(&cfg.claude_bin)
        .args(["auth", "login", "--claudeai"])
        .current_dir(s.workdir())
        .status()
        .context("starting claude auth login")?;
    if !status.success() {
        bail!("could not start claude auth login");
    }
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(500));
        let screen = capture(&s.key, &sock).unwrap_or_default();
        if let Some(url) = find_login_url(&screen) {
            return Ok(LoginStarted { url, code: None });
        }
    }
    let screen = capture(&s.key, &sock).unwrap_or_default();
    login_cancel(&s.key);
    bail!("claude did not print a sign-in link:\n{}", screen.trim())
}

/// Starts a sign-in session for a space: `args` run as the space user, in
/// a tmux of their own (so they outlive this request), in its home.
fn login_session(s: &Run, bin: &Path, args: &[&str]) -> Result<PathBuf> {
    login_cancel(&s.key);
    let user = paths::unix_user(&s.key);
    let ids = sys::lookup_user(&user).with_context(|| format!("user {user} is missing"))?;
    let sock = paths::login_socket(&s.key);
    let dir = sock.parent().expect("socket has a directory");
    sys::mkdir(Path::new("/run/blackthorn-login"), 0o755)?;
    sys::mkdir(dir, 0o700)?;
    sys::chown(dir, ids.uid, ids.gid)?;
    let home = paths::space_home(&s.key);
    // The space may have a tmux server of its own at the socket, which
    // would never let this finish.
    let status = Command::new("timeout")
        .args(["-k", "2", "30", "runuser", "-u", &user, "--", "env"])
        .arg(format!("HOME={}", home.display()))
        .arg("tmux")
        .arg("-S")
        .arg(&sock)
        .args(["new-session", "-d", "-s", "main", "-x", "200", "-y", "50"])
        .arg(bin)
        .args(args)
        .current_dir(s.workdir())
        .status()
        .with_context(|| format!("starting {}", bin.display()))?;
    if !status.success() {
        bail!("could not start {}", bin.display());
    }
    Ok(sock)
}

/// Antigravity with a Google account: `agy acp --login` prints a Google
/// page to open and waits for the code that page gives; `login_finish`
/// types it in. Once it succeeds the space gets its mark (GOOGLE_MARK);
/// if it fails, what it said stays on the screen a while for the hub to
/// show. The settings and the bridge's files drop an API key used before.
fn antigravity_login_start(cfg: &Config, s: &Run) -> Result<LoginStarted> {
    if !cfg.antigravity_bin.is_file() {
        bail!(
            "Antigravity is not installed on the hub (Settings, or sudo thorn antigravity install)"
        );
    }
    let (dir, file) = render::ANTIGRAVITY_SETTINGS;
    write_as_space(&s.key, dir, file, &render::antigravity_settings(false))?;
    write_as_space(&s.key, acp_bridge::STORE, acp_bridge::ENV_FILE, "")?;
    write_as_space(&s.key, acp_bridge::STORE, acp_bridge::AUTH_FILE, "")?;
    login_cancel(&s.key);
    let user = paths::unix_user(&s.key);
    let ids = sys::lookup_user(&user).with_context(|| format!("user {user} is missing"))?;
    let sock = paths::login_socket(&s.key);
    let sdir = sock.parent().expect("socket has a directory");
    sys::mkdir(Path::new("/run/blackthorn-login"), 0o755)?;
    sys::mkdir(sdir, 0o700)?;
    sys::chown(sdir, ids.uid, ids.gid)?;
    let home = paths::space_home(&s.key);
    let mark = format!("$HOME/{}/{GOOGLE_MARK}", acp_bridge::STORE);
    // Wide, so the long Google link is on one line. The command is given
    // as several words, which tmux runs as they are: one word it would run
    // with the user's shell, which for a space is nologin.
    let status = Command::new("timeout")
        .args(["-k", "2", "30", "runuser", "-u", &user, "--", "env"])
        .arg(format!("HOME={}", home.display()))
        .arg("tmux")
        .arg("-S")
        .arg(&sock)
        .args(["new-session", "-d", "-s", "main", "-x", "1000", "-y", "50"])
        .args(["/bin/sh", "-c"])
        .arg(format!(
            "umask 077; \"$0\" acp --login && : > \"{mark}\" || sleep 600"
        ))
        .arg(&cfg.antigravity_bin)
        .current_dir(s.workdir())
        .status()
        .context("starting agy acp --login")?;
    if !status.success() {
        bail!("could not start agy acp --login");
    }
    for _ in 0..90 {
        std::thread::sleep(Duration::from_millis(500));
        let screen = capture(&s.key, &sock).unwrap_or_default();
        if let Some(url) = find_login_url(&screen) {
            return Ok(LoginStarted { url, code: None });
        }
    }
    let screen = capture(&s.key, &sock).unwrap_or_default();
    login_cancel(&s.key);
    bail!(
        "Antigravity did not print a sign-in link:\n{}",
        screen.trim()
    )
}

/// `codex login --device-auth`: it prints a page and a one-time code, and
/// finishes by itself once the code is entered there.
fn codex_login_start(cfg: &Config, s: &Run) -> Result<LoginStarted> {
    if !cfg.codex_bin.is_file() {
        bail!("Codex is not installed on the hub (Settings, or sudo thorn codex install)");
    }
    let sock = login_session(s, &cfg.codex_bin, &["login", "--device-auth"])?;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(500));
        let screen = capture(&s.key, &sock).unwrap_or_default();
        if let Some(started) = find_device_code(&screen) {
            return Ok(started);
        }
    }
    let screen = capture(&s.key, &sock).unwrap_or_default();
    login_cancel(&s.key);
    bail!(
        "codex did not print a sign-in page and code (is device code sign-in turned on for \
         your ChatGPT account or workspace? An API key works too):\n{}",
        screen.trim()
    )
}

/// The page and the one-time code in what `codex login --device-auth`
/// prints: an https link, and a code of letters and digits in groups
/// joined by "-" (such as "ABCD-1234").
pub fn find_device_code(screen: &str) -> Option<LoginStarted> {
    let clean = |w: &str| {
        w.trim_matches(|c: char| {
            !c.is_ascii_alphanumeric() && c != '/' && c != ':' && c != '-' && c != '.'
        })
        .to_string()
    };
    let url = screen
        .split_whitespace()
        .map(clean)
        .find(|w| w.starts_with("https://") && w.len() > 12)?;
    let code = screen.split_whitespace().map(clean).find(|w| {
        !w.starts_with("http")
            && w.contains('-')
            && (7..=20).contains(&w.len())
            && w.split('-').count() >= 2
            && w.split('-').all(|p| {
                p.len() >= 3
                    && p.chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            })
    })?;
    Some(LoginStarted {
        url,
        code: Some(code),
    })
}

/// Signs a Codex space in with an OpenAI API key (`codex login
/// --with-api-key`, the key on its standard input), then starts it.
pub fn login_api_key(name: &str, agent: Option<&str>, api_key: &str) -> Result<()> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    let space = state.space(name)?.clone();
    // The space's agents that a key signs in: the one named, or its only one.
    let keyed: Vec<(Run, SignIn)> = space
        .agents
        .iter()
        .filter(|r| agent.map_or(true, |a| a == r.agent))
        .filter_map(|r| Some((r.clone(), cfg.spec(&r.agent)?.sign_in)))
        .filter(|(_, how)| how.api_key())
        .collect();
    if keyed.len() > 1 {
        let titles: Vec<String> = keyed
            .iter()
            .map(|(r, _)| crate::agents::title(&r.agent))
            .collect();
        bail!(
            "space {name} runs {}: say which the key is for",
            titles.join(" and ")
        );
    }
    let Some((s, how)) = keyed.into_iter().next() else {
        bail!("only Codex and Antigravity sign in with an API key, and space {name} runs neither");
    };
    if how == SignIn::GoogleLink {
        return antigravity_api_key(name, &s, api_key);
    }
    let api_key = api_key.trim();
    if api_key.len() < 20 || api_key.len() > 512 || !api_key.chars().all(|c| c.is_ascii_graphic()) {
        bail!("that does not look like an OpenAI API key");
    }
    if !cfg.codex_bin.is_file() {
        bail!("Codex is not installed on the hub (Settings, or sudo thorn codex install)");
    }
    login_cancel(&s.key);
    let user = paths::unix_user(&s.key);
    let home = paths::space_home(&s.key);
    let mut child = Command::new("timeout")
        .args(["-k", "2", "60", "runuser", "-u", &user, "--", "env"])
        .arg(format!("HOME={}", home.display()))
        .arg(&cfg.codex_bin)
        .args(["login", "--with-api-key"])
        .current_dir(s.workdir())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("running codex login")?;
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().context("codex login's input")?;
        stdin.write_all(api_key.as_bytes())?;
        stdin.write_all(b"\n")?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() || !paths::space_home(&s.key).join(".codex/auth.json").exists() {
        bail!(
            "codex did not accept the key: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    start_after_login(name, &s.agent)?;
    Ok(())
}

/// Signs an Antigravity space in with a Gemini API key: GEMINI_API_KEY
/// for its environment (the bridge's ENV_FILE; Antigravity reads it from
/// nowhere else), its settings naming the Gemini API, and that sign-in for
/// the bridge to name; then (re)starts it.
fn antigravity_api_key(name: &str, r: &Run, api_key: &str) -> Result<()> {
    let api_key = api_key.trim();
    if api_key.len() < 20 || api_key.len() > 512 || !api_key.chars().all(|c| c.is_ascii_graphic()) {
        bail!("that does not look like a Gemini API key");
    }
    login_cancel(&r.key);
    write_as_space(
        &r.key,
        acp_bridge::STORE,
        acp_bridge::ENV_FILE,
        &format!("GEMINI_API_KEY={api_key}\n"),
    )?;
    write_as_space(
        &r.key,
        acp_bridge::STORE,
        acp_bridge::AUTH_FILE,
        "gemini-api-key\n",
    )?;
    let (dir, file) = render::ANTIGRAVITY_SETTINGS;
    write_as_space(&r.key, dir, file, &render::antigravity_settings(true))?;
    start_after_login(name, &r.agent)?;
    Ok(())
}

/// The host of an https address ("" if it has none).
pub fn url_host(url: &str) -> &str {
    let rest = url.strip_prefix("https://").unwrap_or("");
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..end];
    // Anything before an @ is not where it leads.
    let host = host.rsplit('@').next().unwrap_or(host);
    host.split(':').next().unwrap_or(host)
}

/// The providers' own sign-in hosts: Anthropic, OpenAI and Google.
pub fn login_host_known(host: &str) -> bool {
    const KNOWN: [&str; 7] = [
        "claude.ai",
        "claude.com",
        "anthropic.com",
        "openai.com",
        "chatgpt.com",
        "google.com",
        "antigravity.google",
    ];
    let host = host.to_ascii_lowercase();
    KNOWN
        .iter()
        .any(|k| host == *k || host.ends_with(&format!(".{k}")))
}

/// How an agent of a space stands: "running", "stopped", "needs login",
/// "failed" (it keeps exiting), "waiting for you" (its terminal asks
/// something), "unsupported" (no such agent any more), or systemd's word.
pub fn agent_state(cfg: &Config, r: &Run) -> String {
    if !cfg.agent_exists(&r.agent) {
        return "unsupported".into();
    }
    if !logged_in(r) {
        return "needs login".into();
    }
    match sys::unit_state(&paths::space_unit(&r.key)).as_str() {
        // The unit stays active while `thorn _run` starts the agent again
        // and again inside it, and while the agent waits at a question of
        // its own: only its terminal tells.
        "active" => capture(&r.key, &paths::tmux_socket(&r.key))
            .ok()
            .and_then(|screen| screen_trouble(&screen))
            .unwrap_or("running")
            .to_string(),
        "inactive" => "stopped".into(),
        other => other.to_string(),
    }
}

/// What an agent's terminal shows is wrong with it, if anything: "needs
/// login", "failed" (its last start ended and `thorn _run` waits to try
/// again), or "waiting for you" (a yes-or-no question of the agent's own).
pub fn screen_trouble(screen: &str) -> Option<&'static str> {
    let lines: Vec<&str> = screen
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    // Each start: "blackthorn: starting space NAME", then what the agent
    // says, then (if it ends) "blackthorn: restarting in Ns".
    let mut runs: Vec<&[&str]> = lines
        .split(|l| l.starts_with("blackthorn: starting space"))
        .collect();
    let mut last = runs.pop()?;
    if last.is_empty() {
        // Just started again: as the start before it went, for now.
        last = runs.pop()?;
    }
    if last
        .iter()
        .any(|l| l.starts_with("blackthorn: restarting in"))
    {
        return Some(if last.iter().any(|l| says_signed_out(l)) {
            "needs login"
        } else {
            "failed"
        });
    }
    let end = last.last()?.to_ascii_lowercase();
    ["(y/n)", "[y/n]"]
        .iter()
        .any(|q| end.ends_with(q))
        .then_some("waiting for you")
}

/// A Claude chat's window in which no word was said for `hours`, and
/// which rests (not at work, not asking), is closed: Claude Code in it
/// takes some hundred MB for as long as it is open. One a call.
fn close_idle_chat(name: &str, s: &Space, r: &Run, hours: u32) {
    let windows = chat_windows(&r.key);
    if windows.is_empty() {
        return;
    }
    let files = chat_files(&r.key);
    let t = crate::state::now();
    for w in windows {
        let Some((id, path)) = files.iter().find(|(id, _)| id.starts_with(w.as_str())) else {
            continue;
        };
        let Some(written) = std::fs::symlink_metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        else {
            continue;
        };
        if t.saturating_sub(written.as_secs()) < u64::from(hours) * 3600
            || !crate::chat::window_rests(r, &w)
        {
            continue;
        }
        match close_window(&r.key, id) {
            Ok(true) => {
                println!(
                    "space {name}: closed the chat {w} after {hours} hours without a word; Continue opens it again"
                );
                let what = format!("closed its window after {hours} hours without a word");
                let _ = crate::activity::record(&s.key, id, "the hub", "", &what);
            }
            Ok(false) => {}
            Err(e) => eprintln!("space {name}: closing the chat {w}: {e:#}"),
        }
        return;
    }
}

/// Run every minute, and at work once a day: what deleted spaces left
/// and files sent to chats go after the days set under `keep`.
pub fn keep_tick(cfg: &Config, state: &State) {
    let k = &cfg.keep;
    if k.archive_days == 0 && k.upload_days == 0 {
        return;
    }
    let stamp = Path::new(paths::STATE_DIR).join("cleared.stamp");
    let lately = std::fs::metadata(&stamp)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|e| e < Duration::from_secs(24 * 3600));
    if lately {
        return;
    }
    let _ = std::fs::write(&stamp, "");
    if k.archive_days > 0 {
        let limit = Duration::from_secs(u64::from(k.archive_days) * 86400);
        for e in std::fs::read_dir(paths::ARCHIVE_DIR)
            .into_iter()
            .flatten()
            .flatten()
        {
            // Root's own folders (see `retire_run`); a link is not followed.
            let old = std::fs::symlink_metadata(e.path()).is_ok_and(|m| {
                m.is_dir()
                    && m.modified()
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|a| a > limit)
            });
            if old {
                match std::fs::remove_dir_all(e.path()) {
                    Ok(()) => println!(
                        "deleted {}: kept {} days (keep.archive_days)",
                        e.path().display(),
                        k.archive_days
                    ),
                    Err(err) => eprintln!("deleting {}: {err}", e.path().display()),
                }
            }
        }
    }
    if k.upload_days > 0 {
        let days = format!("+{}", k.upload_days.saturating_sub(1));
        for (_, _, r) in state.runs() {
            let dir = r.workdir().join(".uploads");
            if !dir.is_dir() {
                continue;
            }
            // As the space's user: the folder is its own, and may be
            // anything it made of it.
            let Some(dir) = dir.to_str() else { continue };
            let _ = sys::output_as(
                &paths::unix_user(&r.key),
                "find",
                &[
                    dir,
                    "-maxdepth",
                    "1",
                    "-type",
                    "f",
                    "-mtime",
                    &days,
                    "-delete",
                ],
            );
        }
    }
}

/// Run every minute: what the hub does for its agents by itself.
pub fn agents_tick(cfg: &Config, state: &State) {
    for (name, s) in &state.spaces {
        for r in &s.agents {
            let unit = paths::space_unit(&r.key);
            if sys::unit_state(&unit) != "active" {
                continue;
            }
            if r.agent == CLAUDE && cfg.keep.chat_idle_hours > 0 {
                close_idle_chat(name, s, r, cfg.keep.chat_idle_hours);
            }
            // An agent that is no longer one (taken out of config.toml, or
            // of blackthorn): `thorn _run` would start /bin/false for ever,
            // and what an older version started may still be running.
            if !cfg.agent_exists(&r.agent) {
                println!(
                    "space {name}: {} is no agent any more; stopping it",
                    r.agent
                );
                if let Err(e) = sys::systemctl(&["stop", &unit]) {
                    eprintln!("stopping {unit}: {e:#}");
                }
                continue;
            }
            // Claude Code asks once whether to turn Remote Control on: the
            // space was made with it on, so yes.
            if r.agent == CLAUDE {
                let sock = paths::tmux_socket(&r.key);
                let asks = capture(&r.key, &sock).is_ok_and(|screen| asks_remote_control(&screen));
                if asks {
                    println!("space {name}: answering Claude Code's Remote Control question");
                    let sent = sock.to_str().is_some_and(|sock| {
                        sys::output_as(
                            &paths::unix_user(&r.key),
                            "tmux",
                            &["-S", sock, "send-keys", "-t", "main", "y", "Enter"],
                        )
                        .is_ok()
                    });
                    if !sent {
                        eprintln!("space {name}: could not answer it");
                    }
                }
            }
        }
    }
}

/// Claude Code's first-time question before `claude remote-control` serves.
pub fn asks_remote_control(screen: &str) -> bool {
    screen
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .is_some_and(|l| l.starts_with("Enable Remote Control?") && l.ends_with("(y/n)"))
}

/// Claude's terminal says it lost its sign-in (revoked, or expired while
/// the space was off): its file is still there, so nothing else tells.
pub fn says_signed_out(screen: &str) -> bool {
    screen.contains("You must be logged in") || screen.contains("claude auth login")
}

pub fn find_login_url(screen: &str) -> Option<String> {
    screen
        .split_whitespace()
        .find(|w| w.starts_with("https://") && w.contains("oauth"))
        .map(|w| w.to_string())
}

/// Gives the code from the sign-in page to the waiting `claude auth login`,
/// then starts the space.
pub fn login_finish(name: &str, agent: Option<&str>, code: &str) -> Result<()> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?.pick(agent)?.clone();
    let sock = paths::login_socket(&s.key);
    if !sock.exists() {
        bail!("no sign-in is in progress for {name}; start one first");
    }
    let creds = credentials_file(&s).context("this agent signs in on its own terminal")?;
    let how = crate::agents::built_in(&s.agent)
        .map(|a| a.sign_in)
        .unwrap_or_default();
    // Codex finishes by itself once its code is entered on the page; the
    // hub only waits for it.
    if how != SignIn::DeviceCode {
        let code = code.trim();
        if code.is_empty() || code.len() > 512 || !code.chars().all(|c| c.is_ascii_graphic()) {
            bail!("that does not look like a sign-in code");
        }
        send_keys(&s.key, &sock, Some(code), None, true)?;
    }
    // Signed in again, the file was there all along: what tells is that
    // it was written after this sign-in began. (Antigravity's is a mark
    // the sign-in itself leaves.)
    let begun = std::fs::metadata(&sock).and_then(|m| m.modified()).ok();
    let written = || {
        let at = std::fs::metadata(&creds).and_then(|m| m.modified()).ok();
        match (at, begun) {
            (Some(at), Some(begun)) if how != SignIn::GoogleLink => at >= begun,
            (at, _) => at.is_some(),
        }
    };
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(500));
        if written() {
            login_cancel(&s.key);
            start_after_login(name, &s.agent)?;
            return Ok(());
        }
        // `agy acp --login` says so when the code is refused, and stops.
        if how == SignIn::GoogleLink {
            let screen = capture(&s.key, &sock).unwrap_or_default();
            if let Some(l) = screen.lines().find(|l| l.contains("couldn't log in")) {
                let l = l.trim().to_string();
                login_cancel(&s.key);
                bail!("sign-in did not complete; Antigravity says: {l}");
            }
        }
    }
    let screen = capture(&s.key, &sock).unwrap_or_default();
    bail!(
        "sign-in did not complete; {} says:\n{}",
        s.agent,
        screen.trim()
    )
}

/// Ends a sign-in that is in progress, if any.
pub fn login_cancel(key: &str) {
    let sock = paths::login_socket(key);
    if sock.exists() {
        if let Ok(mut c) = sys::command_as(&paths::unix_user(key), "tmux") {
            let _ = c
                .arg("-S")
                .arg(&sock)
                .arg("kill-server")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
    if let Some(dir) = sock.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

// ---------------------------------------------------------------- hosts

/// "user@100.80.0.3" or "user@[fd7a::1]" or "user@fd7a::1".
pub fn parse_target(target: &str) -> Result<(String, IpAddr)> {
    let Some((user, addr)) = target.rsplit_once('@') else {
        bail!("give the host as user@address, e.g. root@100.80.0.3");
    };
    crate::state::validate_remote_user(user)?;
    let addr = addr.trim_start_matches('[').trim_end_matches(']');
    let ip: IpAddr = addr.parse().with_context(|| {
        format!(
            "{addr:?} is not an IP address. blackthorn stores addresses, not names, so a \
             changed DNS record cannot redirect a space; use the host's (tailnet) IP"
        )
    })?;
    Ok((user.to_string(), ip))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scan {
    pub user: String,
    pub address: IpAddr,
    pub port: u16,
    pub host_keys: Vec<String>,
    pub fingerprints: Vec<String>,
    /// For a move: whether the machine at the new address shows host keys
    /// recorded for the one moved (it is the same machine).
    #[serde(default)]
    pub same: Option<bool>,
}

/// Whether two lists of host keys share one: the same machine (a key line
/// is "type base64", maybe with a comment).
pub fn same_machine(recorded: &[String], scanned: &[String]) -> bool {
    let key = |l: &String| l.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    let known: std::collections::HashSet<String> = recorded.iter().map(key).collect();
    scanned.iter().any(|l| known.contains(&key(l)))
}

/// Reads a machine's host keys, for you to confirm before `host_add`.
/// `client` is the address of whoever asks (your SSH or browser connection).
pub fn host_scan(target: &str, port: u16, client: Option<IpAddr>) -> Result<Scan> {
    scan_target(target, port, client, None)
}

/// Reads the host keys at a registered machine's new address, for you to
/// confirm before `host_move`.
pub fn host_move_scan(name: &str, target: &str, port: u16, client: Option<IpAddr>) -> Result<Scan> {
    let mut scan = scan_target(target, port, client, Some(name))?;
    let (_, state) = ctx::read_only()?;
    scan.same = Some(same_machine(&state.host(name)?.host_keys, &scan.host_keys));
    Ok(scan)
}

/// `moving`: the registered machine that will get this address, if any.
fn scan_target(
    target: &str,
    port: u16,
    client: Option<IpAddr>,
    moving: Option<&str>,
) -> Result<Scan> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    if let Some(n) = moving {
        state.host(n)?;
    }
    let (user, address) = parse_target(target)?;
    refuse_address(&cfg, address, client)?;
    check_address_free(&state, address, port, moving)?;
    let host_keys = keys::scan(address, port)?;
    let fingerprints = keys::fingerprints(&host_keys)?;
    Ok(Scan {
        user,
        address,
        port,
        host_keys,
        fingerprints,
        same: None,
    })
}

fn check_address_free(
    state: &State,
    address: IpAddr,
    port: u16,
    except: Option<&str>,
) -> Result<()> {
    if let Some((n, _)) = state
        .hosts
        .iter()
        .find(|(n, h)| Some(n.as_str()) != except && h.address == address && h.port == port)
    {
        bail!("{address} port {port} is already registered as {n}");
    }
    Ok(())
}

/// Whether an address is the hub's own (it can be bound here).
fn hub_itself(address: IpAddr) -> bool {
    address.is_loopback()
        || address.is_unspecified()
        || std::net::UdpSocket::bind(std::net::SocketAddr::new(address, 0)).is_ok()
}

/// Machines blackthorn will not manage: they would have a path back.
fn refuse_address(cfg: &Config, address: IpAddr, client: Option<IpAddr>) -> Result<()> {
    if hub_itself(address) {
        bail!(
            "{address} is this hub itself: a managed machine is another machine, which the spaces \
             reach and which never reaches the hub"
        );
    }
    if cfg.never_manage.contains(&address) {
        bail!(
            "{address} is listed in never_manage in {}: blackthorn must have nothing to do with it",
            paths::CONFIG_FILE
        );
    }
    if cfg.inbound.admin_from.contains(&address) || client == Some(address) {
        bail!(
            "{address} is a device you administer the hub from. A managed machine must never \
             be able to reach the hub, so it cannot be both; manage it from a space only if you \
             stop using it for administration"
        );
    }
    Ok(())
}

/// Registers a machine whose host keys you confirmed (from `host_scan`).
/// The keys are read again and must not have changed. Returns the line to
/// put in its authorized_keys.
pub fn host_add(
    name: &str,
    target: &str,
    port: u16,
    confirmed_keys: &[String],
    client: Option<IpAddr>,
) -> Result<String> {
    let mut ctx = Ctx::open()?;
    validate_name("host", name)?;
    if ctx.state.hosts.contains_key(name) {
        bail!("there is already a host named {name:?}");
    }
    let (user, address) = parse_target(target)?;
    refuse_address(&ctx.cfg, address, client)?;
    let host_keys = keys::scan(address, port)?;
    if host_keys != confirmed_keys {
        bail!("{address}'s host keys changed since you confirmed them; scan again");
    }
    keys::generate(name)?;
    ctx.state.hosts.insert(
        name.to_string(),
        Host {
            address,
            port,
            user,
            host_keys,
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
            open_from: behind_nat(&ctx.cfg, address),
        },
    );
    ctx.commit()?;
    authorized_keys_line(&ctx.cfg, &ctx.state, name)
}

/// Gives a registered machine a new address, login or port (for example its
/// tailnet address instead of its LAN one), with host keys you confirmed
/// (from `host_move_scan`). Its spaces stay; their files and firewall rules
/// follow. Returns the new authorized_keys line, which replaces the old one
/// on the machine.
/// The machine at the new address must show a host key recorded for
/// `name` (it is the same machine), unless `new_keys`: you say it was
/// reinstalled, and compared the new keys on it.
pub fn host_move(
    name: &str,
    target: &str,
    port: u16,
    confirmed_keys: &[String],
    new_keys: bool,
    client: Option<IpAddr>,
) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let recorded = ctx.state.host(name)?.host_keys.clone();
    let (user, address) = parse_target(target)?;
    refuse_address(&ctx.cfg, address, client)?;
    check_address_free(&ctx.state, address, port, Some(name))?;
    let host_keys = keys::scan(address, port)?;
    if host_keys != confirmed_keys {
        bail!("{address}'s host keys changed since you confirmed them; scan again");
    }
    if !new_keys && !same_machine(&recorded, &host_keys) {
        bail!(
            "the machine at {address} is not {name}: its host keys are not the ones recorded for \
             {name}. Only if {name} was reinstalled (new host keys), and you compared them on it, \
             move it anyway (--new-keys; on the web, the box saying so)"
        );
    }
    let open = behind_nat(&ctx.cfg, address);
    let h = ctx.state.hosts.get_mut(name).expect("exists");
    if h.open_from != open && h.setup.is_some() {
        // Its logins there get the new lines.
        h.setup_version = 0;
    }
    h.address = address;
    h.port = port;
    h.user = user;
    h.host_keys = host_keys;
    h.open_from = open;
    ctx.commit()?;
    authorized_keys_line(&ctx.cfg, &ctx.state, name)
}

/// The authorized_keys line for a host, limited to the hub's addresses.
pub fn authorized_keys_line(cfg: &Config, state: &State, name: &str) -> Result<String> {
    let from = from_for(cfg, state.host(name)?);
    keys::authorized_keys_line(name, &from)
}

/// The addresses the key lines and certificates for a machine are limited
/// to: none for one that has the limit off (Host::open_from).
pub(crate) fn from_for(cfg: &Config, h: &Host) -> Vec<IpAddr> {
    if h.open_from {
        Vec::new()
    } else {
        hub_addresses(cfg, h.address)
    }
}

/// The hub reaches a machine on the internet through NAT: the machine is
/// at a public address, and the hub's own address on the way there is a
/// private one, which the machine never sees (it sees the router's). Unless
/// ssh_from says which addresses those are.
pub(crate) fn behind_nat(cfg: &Config, target: IpAddr) -> bool {
    cfg.ssh_from.is_empty()
        && is_public(&target)
        && hub_addresses(cfg, target).iter().all(|a| !is_public(a))
}

/// An address on the internet: not private, tailnet, loopback, link-local
/// or otherwise special.
pub(crate) fn is_public(ip: &IpAddr) -> bool {
    if crate::map::is_tailnet(ip)
        || crate::map::is_lan(ip)
        || ip.is_loopback()
        || ip.is_unspecified()
    {
        return false;
    }
    match ip {
        IpAddr::V4(v) => {
            !(v.is_link_local() || v.is_broadcast() || v.is_documentation() || v.octets()[0] == 0)
        }
        IpAddr::V6(v) => (v.segments()[0] & 0xe000) == 0x2000,
    }
}

/// Turns the from="..." limit on a machine's key lines on or off. On a
/// set-up machine its logins are set up again, with the new lines.
pub fn host_open_from(name: &str, open: bool) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let h = ctx
        .state
        .hosts
        .get_mut(name)
        .with_context(|| format!("no machine named {name}"))?;
    if h.open_from == open {
        return Ok(if open {
            format!("{name}'s key lines already have no address limit")
        } else {
            format!("{name}'s key lines are already limited to the hub's addresses")
        });
    }
    h.open_from = open;
    let set_up = h.setup.is_some();
    if set_up {
        h.setup_version = 0;
    }
    ctx.commit()?;
    Ok(format!(
        "{}; replace blackthorn's key line on {name} with the one shown now{}",
        if open {
            format!("{name}'s key lines no longer have an address limit")
        } else {
            format!("{name}'s key lines are limited to the hub's addresses again")
        },
        if set_up {
            ", and its spaces' logins there are set up again within a minute"
        } else {
            ""
        }
    ))
}

/// The addresses a machine sees the hub's connections come from: ssh_from
/// if set, else the source address the kernel picks on the route to it (on
/// a LAN and on a tailnet alike), else the hub's tailnet addresses.
pub(crate) fn hub_addresses(cfg: &Config, target: IpAddr) -> Vec<IpAddr> {
    if !cfg.ssh_from.is_empty() {
        return cfg.ssh_from.clone();
    }
    let route = sys::output("ip", &["route", "get", &target.to_string()]);
    match route.ok().as_deref().and_then(route_source) {
        Some(src) => vec![src],
        None => tailscale_ips(),
    }
}

/// The `src` address in `ip route get` output.
fn route_source(out: &str) -> Option<IpAddr> {
    let words: Vec<&str> = out.split_whitespace().collect();
    words
        .windows(2)
        .find(|w| w[0] == "src")
        .and_then(|w| w[1].parse().ok())
}

pub fn host_pubkey(name: &str) -> Result<String> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    authorized_keys_line(&cfg, &state, name)
}

/// The hub's tailnet addresses, if tailscale is installed and up.
pub fn tailscale_ips() -> Vec<IpAddr> {
    sys::output("tailscale", &["ip"])
        .map(|o| o.lines().filter_map(|l| l.trim().parse().ok()).collect())
        .unwrap_or_default()
}

/// Forgets a machine and deletes its key. Refused while spaces work on it.
pub fn host_rm(name: &str) -> Result<()> {
    let mut ctx = Ctx::open()?;
    ctx.state.host(name)?;
    let users: Vec<String> = ctx
        .state
        .spaces_on(name)
        .into_iter()
        .map(String::from)
        .collect();
    if !users.is_empty() {
        bail!(
            "spaces work on {name}: {}; take it from them first (thorn disconnect SPACE {name}), \
             or remove them (thorn rm SPACE)",
            users.join(", ")
        );
    }
    ctx.state.hosts.remove(name);
    ctx.commit()?;
    keys::remove(name)
}

/// Renames a machine. Its spaces keep working on it; what they call it in
/// SSH (`ssh <name>`) and in their instructions changes with it.
pub fn host_rename(old: &str, new: &str) -> Result<()> {
    let mut ctx = Ctx::open()?;
    validate_name("host", new)?;
    if ctx.state.hosts.contains_key(new) {
        bail!("there is already a machine named {new:?}");
    }
    let h = ctx.state.host(old)?.clone();
    let moves = [
        (paths::key_file(old), paths::key_file(new)),
        (paths::pubkey_file(old), paths::pubkey_file(new)),
        (paths::ro_key_file(old), paths::ro_key_file(new)),
        (paths::ro_pubkey_file(old), paths::ro_pubkey_file(new)),
    ];
    for (_, to) in &moves {
        if to.exists() {
            bail!("{} is in the way; move it aside first", to.display());
        }
    }
    let move_keys = |back: bool| -> Result<()> {
        for (a, b) in &moves {
            let (from, to) = if back { (b, a) } else { (a, b) };
            if from.exists() {
                std::fs::rename(from, to)
                    .with_context(|| format!("moving {} to {}", from.display(), to.display()))?;
            }
        }
        Ok(())
    };
    move_keys(false)?;
    ctx.state.hosts.remove(old);
    ctx.state.hosts.insert(new.to_string(), h);
    for s in ctx.state.spaces.values_mut() {
        for m in s.machines.iter_mut().filter(|m| m.host == old) {
            m.host = new.to_string();
        }
    }
    if let Err(e) = ctx.commit() {
        let _ = move_keys(true);
        return Err(e);
    }
    Ok(())
}

/// Cuts every space off from a machine, now. Returns when the block ends.
pub fn host_block(name: &str, secs: Option<u64>, reason: Option<String>) -> Result<Option<u64>> {
    let mut ctx = Ctx::open()?;
    ctx.state.host(name)?;
    let now = ctx.now;
    let until = secs.map(|s| now + s);
    ctx.state.hosts.get_mut(name).expect("checked").block = Some(Block {
        since: now,
        until,
        reason: reason.filter(|r| !r.trim().is_empty()),
    });
    ctx.commit()?;
    Ok(until)
}

pub fn host_unblock(name: &str) -> Result<()> {
    let mut ctx = Ctx::open()?;
    ctx.state.host(name)?;
    ctx.state.hosts.get_mut(name).expect("checked").block = None;
    ctx.commit()
}

/// Logs in with the host's key as root (not subject to the space firewall)
/// and runs `uname -s`. Records the machine's OS. Returns it.
pub fn host_check(name: &str) -> Result<Os> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let h = state.host(name)?.clone();
    let run = |cmd: &str| crate::remote::ssh(name, &h, &paths::key_file(name), &h.user, cmd, None);
    let out = run("uname -s")?;
    // 255: ssh itself failed (not let in, not reached).
    if out.status.code() == Some(255) {
        bail!(
            "could not log in to {name}: {}\nis the line from `thorn host pubkey {name}` in its authorized_keys?",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let uname = String::from_utf8_lossy(&out.stdout).to_string();
    let os = match Os::from_uname(&uname) {
        Some(os) if out.status.success() => os,
        _ => {
            // No uname: Windows, in cmd.exe or PowerShell?
            let cmd = run("echo %OS%")?;
            let ps = run("echo $env:OS")?;
            Os::from_windows(
                &String::from_utf8_lossy(&cmd.stdout),
                &String::from_utf8_lossy(&ps.stdout),
            )
            .with_context(|| {
                format!(
                    "logged in, but {name} runs {:?}; blackthorn supports Linux, macOS and Windows machines",
                    uname.trim()
                )
            })?
        }
    };
    if os != h.os {
        let mut ctx = Ctx::open()?;
        if let Some(host) = ctx.state.hosts.get_mut(name) {
            host.os = os;
        }
        ctx.commit()?;
    }
    // And how far its clock is off: certificates depend on it.
    if matches!(os, Os::Linux | Os::Macos) {
        let h = Host { os, ..h };
        match crate::clock::measure(name, &h) {
            Ok(o) => crate::clock::record(name, o),
            Err(e) => eprintln!("{e:#}"),
        }
    }
    Ok(os)
}

/// Reads a machine's host keys again. Returns the scan and whether they
/// differ from the recorded ones.
pub fn host_rescan(name: &str) -> Result<(Scan, bool)> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let h = state.host(name)?;
    let host_keys = keys::scan(h.address, h.port)?;
    let changed = host_keys != h.host_keys;
    Ok((
        Scan {
            user: h.user.clone(),
            address: h.address,
            port: h.port,
            fingerprints: keys::fingerprints(&host_keys)?,
            host_keys,
            same: None,
        },
        changed,
    ))
}

/// Saves new host keys you confirmed (from `host_rescan`).
pub fn host_rescan_confirm(name: &str, confirmed_keys: &[String]) -> Result<()> {
    let mut ctx = Ctx::open()?;
    let h = ctx.state.host(name)?.clone();
    let fresh = keys::scan(h.address, h.port)?;
    if fresh != confirmed_keys {
        bail!("{name}'s host keys changed again since you confirmed them; scan again");
    }
    ctx.state.hosts.get_mut(name).expect("exists").host_keys = fresh;
    ctx.commit()
}

/// The address of the SSH client this command runs under, if any.
pub fn ssh_client() -> Option<IpAddr> {
    std::env::var("SSH_CONNECTION")
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

// ------------------------------------------------------------- settings

/// The settings the web UI and `thorn config` can change, with what they
/// mean. Everything else stays in config.toml.
pub const SETTINGS: &[(&str, &str)] = &[
    (
        "inbound.admin_from",
        crate::i18n::nt(
            "Your devices: only these addresses may connect to the hub's SSH and web UI. \
             Empty: anything that can reach the hub may try.",
        ),
    ),
    (
        "never_manage",
        crate::i18n::nt(
            "Machines blackthorn must never manage, such as your tailnet's control server. \
             Their connections to the hub are dropped.",
        ),
    ),
    (
        "inbound.deny_from",
        crate::i18n::nt(
            "More addresses whose connections to the hub are always dropped.",
        ),
    ),
    (
        "web.listen",
        crate::i18n::nt(
            "Where the web UI listens, as address:port, e.g. the hub's tailnet address :7180.",
        ),
    ),
    (
        "web.session_hours",
        crate::i18n::nt(
            "How long a web login lasts, in hours (1 to 720), and a browser's unlock to type into chats.",
        ),
    ),
    (
        "web.idle_logout",
        crate::i18n::nt(
            "Log out of the web UI after a while without use (true or false).",
        ),
    ),
    (
        "web.idle_minutes",
        crate::i18n::nt(
            "How long without use, with web.idle_logout, in minutes (1 to 1440).",
        ),
    ),
    (
        "keep.chat_idle_hours",
        crate::i18n::nt(
            "Close a Claude chat's window on the hub after this many hours without a word in it \
             (0: never). It stays in the lists; Continue opens it again.",
        ),
    ),
    (
        "keep.archive_days",
        crate::i18n::nt(
            "Delete what a deleted space left on the hub after this many days (0: never).",
        ),
    ),
    (
        "keep.upload_days",
        crate::i18n::nt(
            "Delete files sent to chats after this many days (0: never).",
        ),
    ),
    (
        "ssh_from",
        crate::i18n::nt(
            "The hub's own addresses for from=\"...\" in key lines. Empty: found for each machine.",
        ),
    ),
    (
        "egress.https_anywhere",
        crate::i18n::nt(
            "Spaces may open HTTPS to the internet (true or false): any public address, never a \
             private, tailnet or link-local one. Claude Code needs it.",
        ),
    ),
    (
        "web.language",
        crate::i18n::nt(
            "The web UI's language for the login page and for accounts that chose none: auto \
             (each browser's own), or en, zh-TW, zh-CN, ja, ko, es, fr, de.",
        ),
    ),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Setting {
    pub key: String,
    pub value: String,
    pub help: String,
}

pub fn config_show() -> Result<Vec<Setting>> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    Ok(SETTINGS
        .iter()
        .map(|(k, h)| Setting {
            key: k.to_string(),
            value: setting_value(&cfg, k),
            help: h.to_string(),
        })
        .collect())
}

fn setting_value(cfg: &Config, key: &str) -> String {
    fn list<T: ToString>(v: &[T]) -> String {
        v.iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
    match key {
        "inbound.admin_from" => list(&cfg.inbound.admin_from),
        "never_manage" => list(&cfg.never_manage),
        "inbound.deny_from" => list(&cfg.inbound.deny_from),
        "web.listen" => list(&cfg.web.listen),
        "web.session_hours" => cfg.web.session_hours.to_string(),
        "web.idle_logout" => cfg.web.idle_logout.to_string(),
        "web.idle_minutes" => cfg.web.idle_minutes.to_string(),
        "web.language" => cfg.web.language.clone(),
        "keep.chat_idle_hours" => cfg.keep.chat_idle_hours.to_string(),
        "keep.archive_days" => cfg.keep.archive_days.to_string(),
        "keep.upload_days" => cfg.keep.upload_days.to_string(),
        "ssh_from" => list(&cfg.ssh_from),
        "egress.https_anywhere" => cfg.egress.https_anywhere.to_string(),
        _ => String::new(),
    }
}

fn parse_bool(key: &str, value: &str) -> Result<bool> {
    Ok(match value {
        "true" | "yes" | "on" => true,
        "false" | "no" | "off" => false,
        _ => bail!("{key} is true or false, not {value:?}"),
    })
}

/// Addresses separated by commas or spaces; empty is an empty list.
fn parse_list<T: std::str::FromStr>(key: &str, value: &str) -> Result<Vec<T>>
where
    T::Err: std::fmt::Display,
{
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<T>().map_err(|e| anyhow!("{key}: {s:?}: {e}")))
        .collect()
}

fn toml_list<T: ToString>(v: &[T]) -> toml_edit::Item {
    let mut a = toml_edit::Array::new();
    for x in v {
        a.push(x.to_string());
    }
    toml_edit::value(a)
}

/// What a settings change did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigChange {
    pub changed: Vec<String>,
    /// The web UI's new addresses, when it moved (it restarts on them).
    pub web_moved: Option<Vec<String>>,
}

/// Changes settings (`key`, `value` pairs) in config.toml, keeping its
/// comments, and applies them. Refused if it would lock out `client` (the
/// address of whoever asks) or make a managed machine an admin device.
/// `from_web`: the web UI may not turn itself off.
pub fn config_set(
    changes: &[(String, String)],
    client: Option<IpAddr>,
    from_web: bool,
) -> Result<ConfigChange> {
    let ctx = Ctx::open()?;
    let text = std::fs::read_to_string(paths::CONFIG_FILE).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .with_context(|| format!("reading {}", paths::CONFIG_FILE))?;
    let mut cfg = ctx.cfg.clone();
    let mut out = ConfigChange::default();
    for (key, value) in changes {
        let value = value.trim();
        match key.as_str() {
            "inbound.admin_from" => {
                cfg.inbound.admin_from = parse_list(key, value)?;
                doc["inbound"]["admin_from"] = toml_list(&cfg.inbound.admin_from);
            }
            "never_manage" => {
                cfg.never_manage = parse_list(key, value)?;
                doc["never_manage"] = toml_list(&cfg.never_manage);
            }
            "inbound.deny_from" => {
                cfg.inbound.deny_from = parse_list(key, value)?;
                doc["inbound"]["deny_from"] = toml_list(&cfg.inbound.deny_from);
            }
            "web.listen" => {
                cfg.web.listen = parse_list::<SocketAddr>(key, value)?;
                doc["web"]["listen"] = toml_list(&cfg.web.listen);
            }
            "web.language" => {
                let v = value.trim();
                cfg.web.language = if v.is_empty() || v.eq_ignore_ascii_case(crate::i18n::AUTO) {
                    crate::i18n::AUTO.to_string()
                } else {
                    crate::i18n::known(v)
                        .with_context(|| {
                            format!("{key} is auto or one of en, zh-TW, zh-CN, ja, ko, es, fr, de")
                        })?
                        .to_string()
                };
                doc["web"]["language"] = toml_edit::value(cfg.web.language.as_str());
            }
            "web.idle_logout" => {
                cfg.web.idle_logout = parse_bool(key, value)?;
                doc["web"]["idle_logout"] = toml_edit::value(cfg.web.idle_logout);
            }
            "web.idle_minutes" => {
                cfg.web.idle_minutes = value
                    .parse()
                    .ok()
                    .filter(|m| (1..=1440).contains(m))
                    .with_context(|| format!("{key} is a number of minutes, 1 to 1440"))?;
                doc["web"]["idle_minutes"] = toml_edit::value(i64::from(cfg.web.idle_minutes));
            }
            "web.session_hours" => {
                cfg.web.session_hours = value
                    .parse()
                    .ok()
                    .filter(|h| (1..=720).contains(h))
                    .with_context(|| format!("{key} is a number of hours, 1 to 720"))?;
                doc["web"]["session_hours"] = toml_edit::value(i64::from(cfg.web.session_hours));
            }
            "keep.chat_idle_hours" | "keep.archive_days" | "keep.upload_days" => {
                let n: u32 = value
                    .parse()
                    .ok()
                    .filter(|n| *n <= 3650)
                    .with_context(|| format!("{key} is a number, 0 (never) to 3650"))?;
                let field = key.trim_start_matches("keep.");
                match field {
                    "chat_idle_hours" => cfg.keep.chat_idle_hours = n,
                    "archive_days" => cfg.keep.archive_days = n,
                    _ => cfg.keep.upload_days = n,
                }
                // Back at 0 it leaves the file, as one never set.
                if n == 0 {
                    if let Some(t) = doc.get_mut("keep").and_then(|k| k.as_table_like_mut()) {
                        t.remove(field);
                    }
                    if doc
                        .get("keep")
                        .and_then(|k| k.as_table_like())
                        .is_some_and(|t| t.is_empty())
                    {
                        doc.remove("keep");
                    }
                } else {
                    doc["keep"][field] = toml_edit::value(i64::from(n));
                }
            }
            "ssh_from" => {
                cfg.ssh_from = parse_list(key, value)?;
                doc["ssh_from"] = toml_list(&cfg.ssh_from);
            }
            "egress.https_anywhere" => {
                cfg.egress.https_anywhere = parse_bool(key, value)?;
                doc["egress"]["https_anywhere"] = toml_edit::value(cfg.egress.https_anywhere);
            }
            _ => bail!("unknown setting {key:?}; `thorn config show` lists them"),
        }
        if !out.changed.contains(key) {
            out.changed.push(key.clone());
        }
    }
    check_settings(&cfg, &ctx.state, client, from_web, &local_addresses())?;
    let new_text = doc.to_string();
    let parsed: Config = toml::from_str(&new_text)
        .with_context(|| format!("the change would break {}", paths::CONFIG_FILE))?;
    if parsed != cfg {
        bail!(
            "the change was not written as expected; edit {} by hand",
            paths::CONFIG_FILE
        );
    }
    sys::write_file(Path::new(paths::CONFIG_FILE), &new_text, 0o600, None)?;
    apply::firewall_rules(&cfg, &ctx.state, ctx.now, true)?;
    apply::everything(&cfg, &ctx.state, ctx.now)?;
    if cfg.web.listen != ctx.cfg.web.listen {
        out.web_moved = Some(
            cfg.web
                .listen
                .iter()
                .map(|a| format!("http://{a}/"))
                .collect(),
        );
    }
    Ok(out)
}

fn check_settings(
    cfg: &Config,
    state: &State,
    client: Option<IpAddr>,
    from_web: bool,
    local: &[IpAddr],
) -> Result<()> {
    for (n, h) in &state.hosts {
        if cfg.inbound.admin_from.contains(&h.address) {
            bail!(
                "{} is machine {n}: a managed machine must never be able to reach the hub, \
                 so it cannot be an admin device",
                h.address
            );
        }
        if cfg.never_manage.contains(&h.address) {
            bail!(
                "{} is machine {n}, which blackthorn manages; remove it first (thorn host rm {n})",
                h.address
            );
        }
    }
    if let Some(c) = client {
        let shut_out = (!cfg.inbound.admin_from.is_empty() && !cfg.inbound.admin_from.contains(&c))
            || cfg.inbound.deny_from.contains(&c)
            || cfg.never_manage.contains(&c);
        if shut_out {
            bail!(
                "this would lock you out: you are connected from {c}, which would no longer be \
                 let in. Add {c} to inbound.admin_from, or make this change from the hub's console"
            );
        }
    }
    if from_web && cfg.web.listen.is_empty() {
        bail!("the web UI cannot turn itself off; use `sudo thorn web disable` on the hub");
    }
    if !local.is_empty() {
        for a in &cfg.web.listen {
            if !a.ip().is_unspecified() && !local.contains(&a.ip()) {
                bail!(
                    "{} is not an address of this machine; the web UI could not listen there",
                    a.ip()
                );
            }
        }
    }
    Ok(())
}

/// This machine's own addresses (empty if `ip` cannot tell).
fn local_addresses() -> Vec<IpAddr> {
    sys::output("ip", &["-o", "addr", "show"])
        .map(|o| parse_ip_addr(&o))
        .unwrap_or_default()
}

fn parse_ip_addr(out: &str) -> Vec<IpAddr> {
    out.lines()
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            let i = w.iter().position(|x| *x == "inet" || *x == "inet6")?;
            w.get(i + 1)?.split('/').next()?.parse().ok()
        })
        .collect()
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
        assert!(!p("100.80.0.6"));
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
                address: ip("100.80.0.3"),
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
        cfg.inbound.admin_from = vec![ip("100.64.0.2"), ip("100.80.0.3")];
        assert!(check_settings(&cfg, &state, me, true, &local).is_err());
        cfg.inbound.admin_from = vec![ip("100.64.0.2")];
        cfg.never_manage = vec![ip("100.80.0.3")];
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
        let tailnet = "100.80.0.3 dev tailscale0 table 52 src 100.64.0.10 uid 0 \n    cache \n";
        assert_eq!(route_source(tailnet), Some("100.64.0.10".parse().unwrap()));
        assert_eq!(route_source(""), None);
        assert_eq!(route_source("unreachable 10.9.9.9"), None);
    }

    #[test]
    fn targets() {
        assert_eq!(
            parse_target("root@100.80.0.3").unwrap(),
            ("root".into(), "100.80.0.3".parse().unwrap())
        );
        assert_eq!(
            parse_target("me@[fd7a::1]").unwrap().1,
            "fd7a::1".parse::<IpAddr>().unwrap()
        );
        assert!(parse_target("100.80.0.3").is_err());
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
          "Self": {"HostName": "frakw-blackthorn", "TailscaleIPs": ["100.80.0.6", "fd7a:115c:a1e0::6"], "OS": "linux", "Online": true},
          "Peer": {
            "k1": {"HostName": "rosemary", "TailscaleIPs": ["100.80.0.2"], "OS": "macOS", "Online": true},
            "k2": {"HostName": "", "DNSName": "basil.tail.example.", "TailscaleIPs": ["100.80.0.4"], "OS": "android", "Online": false}
          }
        }"#;
        let p = parse_tailscale_status(status);
        assert_eq!(p.len(), 3);
        assert!(p[0].hub && p[0].name == "frakw-blackthorn" && p[0].ips.len() == 2);
        assert_eq!(p[1].name, "basil");
        assert!(!p[1].online);
        assert_eq!(p[2].name, "rosemary");
        assert_eq!(p[2].ips, vec!["100.80.0.2".parse::<IpAddr>().unwrap()]);
        assert!(parse_tailscale_status("not json").is_empty());
    }
}
