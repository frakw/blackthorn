//! Brings the system in line with the state: firewall, per-space files, and
//! the keys in each space's agent. Every command that changes state ends by
//! calling `everything`; it is safe to run at any time.

use crate::config::{self, Config};
use crate::firewall::{self, InboundPlan, Plan, SpaceRules};
use crate::state::{Run, Space, State};
use crate::{keys, paths, render, sys};
use anyhow::{Context, Result};
use std::net::IpAddr;
use std::path::Path;

/// Where the last applied ruleset is kept, to skip identical reloads.
const LAST_RULESET: &str = "/run/blackthorn-firewall.nft";

pub fn everything(cfg: &Config, state: &State, now: u64) -> Result<()> {
    firewall_rules(cfg, state, now, false)?;
    for (name, s) in &state.spaces {
        space_files(cfg, state, name, s, now)
            .with_context(|| format!("updating files of space {name}"))?;
        // Its certificate first (where its machines take them): the agent
        // loads it with the key.
        if let Err(e) = crate::ca::refresh_space(cfg, state, name, now) {
            eprintln!("warning: the certificate of space {name}: {e:#}");
        }
        let keys = agent_keys(state, name, now);
        for r in &s.agents {
            keys::sync_agent(&r.key, &keys)
                .with_context(|| format!("updating the keys of space {name} ({})", r.agent))?;
        }
    }
    Ok(())
}

/// The keys a space's agent holds: one per machine it may reach now, for
/// the login it uses there.
pub fn agent_keys(state: &State, space: &str, now: u64) -> Vec<std::path::PathBuf> {
    let mut v: Vec<std::path::PathBuf> = state
        .logins(space, now)
        .into_iter()
        .map(|l| l.key)
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Every address that must never open a connection to the hub.
pub fn denied_inbound(cfg: &Config, state: &State) -> Vec<IpAddr> {
    let mut v: Vec<IpAddr> = state.hosts.values().map(|h| h.address).collect();
    v.extend(cfg.never_manage.iter().copied());
    v.extend(cfg.inbound.deny_from.iter().copied());
    v.sort();
    v.dedup();
    v
}

/// SSH, the web UI, and Tailscale's web interface (if it is on).
pub fn admin_ports(cfg: &Config) -> Vec<u16> {
    let mut ports = vec![cfg.inbound.ssh_port, crate::ops::TAILSCALE_WEB_PORT];
    ports.extend(cfg.web.listen.iter().map(|a| a.port()));
    ports.sort();
    ports.dedup();
    ports
}

pub fn plan(cfg: &Config, state: &State, now: u64) -> Plan {
    let mut spaces = Vec::new();
    // Each agent of a space's has a Unix user of its own; all of them may
    // reach the space's machines.
    for (name, _, r) in state.runs() {
        let Some(ids) = sys::lookup_user(&r.user()) else {
            eprintln!(
                "warning: {} of space {name} has no Unix user; it is not running",
                r.agent
            );
            continue;
        };
        let allow = state
            .reachable_hosts(name, now)
            .into_iter()
            .map(|(n, h)| (n.to_string(), h.address, h.port))
            .collect();
        spaces.push(SpaceRules {
            name: format!("{name} ({})", r.agent),
            uid: ids.uid,
            allow,
        });
    }
    let dns = if cfg.egress.dns.is_empty() {
        std::fs::read_to_string("/etc/resolv.conf")
            .map(|t| config::parse_resolv_conf(&t))
            .unwrap_or_default()
    } else {
        cfg.egress.dns.clone()
    };
    Plan {
        spaces,
        dns,
        https_anywhere: cfg.egress.https_anywhere,
        inbound: InboundPlan {
            deny_from: denied_inbound(cfg, state),
            admin_from: cfg.inbound.admin_from.clone(),
            admin_ports: admin_ports(cfg),
            closed_ports: if crate::ops::tailscale_web_client() {
                Vec::new()
            } else {
                vec![crate::ops::TAILSCALE_WEB_PORT]
            },
        },
    }
}

/// Loads the ruleset if it differs from the last one loaded (or `force`).
/// Returns whether it was loaded.
pub fn firewall_rules(cfg: &Config, state: &State, now: u64, force: bool) -> Result<bool> {
    let ruleset = firewall::render(&plan(cfg, state, now));
    let last = std::fs::read_to_string(LAST_RULESET).unwrap_or_default();
    if !force && last == ruleset && firewall::show().is_ok() {
        return Ok(false);
    }
    firewall::apply(&ruleset)?;
    sys::write_file(Path::new(LAST_RULESET), &ruleset, 0o600, None)?;
    Ok(true)
}

pub fn space_files(cfg: &Config, state: &State, name: &str, s: &Space, now: u64) -> Result<()> {
    for r in &s.agents {
        run_files(cfg, state, name, s, r, now)
            .with_context(|| format!("the files of its {}", r.agent))?;
    }
    Ok(())
}

/// One agent's: its ssh settings, instructions and launch file.
pub fn run_files(
    cfg: &Config,
    state: &State,
    name: &str,
    s: &Space,
    r: &Run,
    now: u64,
) -> Result<()> {
    let home = r.home();
    if !home.exists() {
        return Ok(());
    }
    let logins = state.logins(name, now);

    // ~/.ssh belongs to root so the generated files are not the agent's to
    // change (see THREAT_MODEL.md for what that does and does not stop).
    // The home is the agent's: it may have made ~/.ssh a link to a folder
    // of root's, so nothing here goes by path.
    let ssh_dir = sys::root_dir_in(&home, ".ssh", 0o755)?;
    sys::write_file_at(
        &ssh_dir,
        "config",
        &render::ssh_config(&r.key, &logins, &state.unavailable(name, now)),
        0o644,
    )?;
    sys::write_file_at(
        &ssh_dir,
        "known_hosts",
        &render::known_hosts(&logins),
        0o644,
    )?;

    // The work folder is in the home too.
    let mut text = render::instructions(name, state, now, &render::hub_tools());
    if s.share_chats && s.agents.len() > 1 {
        text.push_str(&render::peers_note(&r.key));
    }
    if s.mail {
        text.push_str(&crate::ops::mail_note(s, r));
    }
    if let Some(workdir) = sys::dir_in(&home, &r.dir)? {
        sys::write_file_at(&workdir, &cfg.instructions_file(&r.agent), &text, 0o644)?;
    }
    // Antigravity's chats from its app need not start in the work folder:
    // its global rules have the same.
    if let Some(a) = cfg.spec(&r.agent) {
        if let Some((dir, file)) = &a.global_rules {
            if let Some(dir) = sys::dir_in(&home, dir)? {
                if let Err(e) = sys::write_file_at(&dir, file, &text, 0o644) {
                    eprintln!(
                        "warning: {}'s global rules for space {name}: {e:#}",
                        a.title
                    );
                }
            }
        }
    }

    // Read by the agent's own user (thorn _run) and root alone: another
    // space's user is not to learn its name, chats or folders.
    let launch = render::launch(name, s, r, cfg);
    let group = sys::lookup_user(&paths::unix_user(&r.key)).map(|u| (0, u.gid));
    sys::write_file(
        &paths::launch_file(&r.key),
        &toml::to_string(&launch)?,
        if group.is_some() { 0o640 } else { 0o644 },
        group,
    )?;
    Ok(())
}
