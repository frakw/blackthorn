//! `thorn doctor`: what a hub needs to work, checked one by one, each
//! finding with what to do about it. `--report` adds what someone helping
//! you needs to see (the system, the units' states, the last lines of the
//! hub's own logs) with e-mail addresses and anything that looks like a
//! key cut short: blackthorn sends nothing home, so this is how a problem
//! reaches whoever can help.

use crate::{config::Config, ctx, notify, ops, paths, sys, units};
use anyhow::Result;
use std::fmt::Write as _;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    /// Worth knowing; nothing is wrong.
    Note,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub level: Level,
    pub what: String,
    /// What to do about it.
    pub next: Option<String>,
}

fn finding(level: Level, what: impl Into<String>, next: Option<&str>) -> Finding {
    Finding {
        level,
        what: what.into(),
        next: next.map(str::to_string),
    }
}

/// What the checks look at, gathered once.
#[derive(Debug, Default)]
pub struct Facts {
    /// Packages (by Debian's names) whose programs are missing.
    pub missing: Vec<String>,
    /// The hub's own units that should run, and their states.
    pub units: Vec<(String, String)>,
    pub firewall: bool,
    pub clock: Option<bool>,
    /// Room where the spaces live: (available, total) bytes.
    pub disk: Option<(u64, u64)>,
    pub memory_mb: Option<u64>,
    pub web: bool,
    pub https: bool,
    pub admin_from_anywhere: bool,
    pub notify: bool,
    /// Agents blackthorn installs: id, product, version when installed.
    pub programs: Vec<(String, String, Option<String>)>,
    /// Each agent of each space: space, agent, state, runs an older thorn.
    pub agents: Vec<(String, String, String, bool)>,
    /// Each machine with something wrong: name, what.
    pub machines: Vec<(String, String)>,
    pub machine_count: usize,
}

const GB: u64 = 1 << 30;

/// The findings, worst news in the order of the checks (not sorted: the
/// order is the order one would fix things in).
pub fn findings(f: &Facts) -> Vec<Finding> {
    use Level::*;
    let mut out = Vec::new();

    if f.missing.is_empty() {
        out.push(finding(
            Ok,
            "the programs the hub needs are installed",
            None,
        ));
    } else {
        out.push(finding(
            Fail,
            format!("missing programs: {}", f.missing.join(" ")),
            Some("install them with your system's package manager, then: sudo thorn init"),
        ));
    }

    let down: Vec<&(String, String)> = f.units.iter().filter(|(_, s)| s != "active").collect();
    if down.is_empty() {
        out.push(finding(Ok, "the hub's own services run", None));
    }
    for (unit, state) in down {
        out.push(Finding {
            level: Fail,
            what: format!("{unit} is {state}"),
            next: Some(format!(
                "journalctl -u {unit} -n 50, then: sudo systemctl restart {unit}"
            )),
        });
    }

    if f.firewall {
        out.push(finding(Ok, "the firewall is loaded", None));
    } else {
        out.push(finding(
            Fail,
            "the firewall is not loaded: spaces are not held to their machines",
            Some("sudo thorn apply"),
        ));
    }

    match f.clock {
        Some(true) => out.push(finding(Ok, "the clock is kept right by NTP", None)),
        Some(false) => out.push(finding(
            Warn,
            "the clock is not kept right by NTP: codes from an authenticator app get refused once it drifts",
            Some("sudo timedatectl set-ntp true"),
        )),
        None => out.push(finding(
            Note,
            "whether the clock is kept right is not known (no timedatectl)",
            None,
        )),
    }

    if let Some((free, total)) = f.disk {
        let what = format!(
            "{} GB free of {} GB where the spaces live",
            free / GB,
            total.div_ceil(GB)
        );
        let level = if free < GB {
            Fail
        } else if free < 5 * GB {
            Warn
        } else {
            Ok
        };
        out.push(finding(
            level,
            what,
            (level != Ok)
                .then_some("sudo thorn status shows each space; old chats: [keep] in config.toml"),
        ));
    }
    if let Some(mb) = f.memory_mb {
        if mb < 300 {
            out.push(finding(
                Warn,
                format!("{mb} MB of memory available: agents get killed when it runs out"),
                Some("stop spaces you do not use, or give the hub more memory"),
            ));
        } else {
            out.push(finding(Ok, format!("{mb} MB of memory available"), None));
        }
    }

    if !f.web {
        out.push(finding(
            Note,
            "the web UI is off",
            Some("sudo thorn web enable"),
        ));
    } else if f.https {
        out.push(finding(Ok, "the web UI is served over HTTPS", None));
    } else {
        out.push(finding(
            Warn,
            "the web UI is served without HTTPS: no passkeys, no app on a phone's home screen",
            Some("sudo thorn web https --help"),
        ));
    }
    if f.admin_from_anywhere {
        out.push(finding(
            Note,
            "SSH and the web UI are open to every address that reaches the hub",
            Some("inbound.admin_from in config.toml names those that may"),
        ));
    }
    if !f.notify {
        out.push(finding(
            Note,
            "no notifications: nothing tells you when an agent waits for an answer",
            Some("sudo thorn notify set"),
        ));
    }

    let uses = |id: &str| f.agents.iter().any(|(_, a, _, _)| a == id);
    for (id, product, version) in &f.programs {
        match version {
            Some(v) => out.push(finding(Ok, format!("{product}: {v}"), None)),
            None if uses(id) => out.push(Finding {
                level: Fail,
                what: format!("{product} is not installed, and a space uses it"),
                next: Some(format!("sudo thorn agent install {id}")),
            }),
            None => out.push(Finding {
                level: Note,
                what: format!("{product} is not installed"),
                next: Some(format!("sudo thorn agent install {id}")),
            }),
        }
    }

    let mut fine = 0;
    for (space, agent, state, stale) in &f.agents {
        let of = format!("--agent {agent}");
        match state.as_str() {
            "failed" => out.push(Finding {
                level: Fail,
                what: format!("{agent} of space {space} failed"),
                next: Some(format!(
                    "sudo thorn attach {space} {of} shows why, then: sudo thorn restart {space} {of}"
                )),
            }),
            "waiting for you" => out.push(Finding {
                level: Warn,
                what: format!("{agent} of space {space} waits for an answer at its terminal"),
                next: Some(format!("sudo thorn attach {space} {of}")),
            }),
            "needs login" => out.push(Finding {
                level: Warn,
                what: format!("{agent} of space {space} is not signed in"),
                next: Some(format!("sudo thorn login {space} {of}")),
            }),
            "unsupported" => out.push(Finding {
                level: Warn,
                what: format!("{agent} of space {space} is no longer supported: it does not run"),
                next: Some(format!("sudo thorn agent rm {space} {agent}")),
            }),
            _ if *stale => out.push(Finding {
                level: Warn,
                what: format!(
                    "{agent} of space {space} still runs the thorn from before an update"
                ),
                next: Some(format!("sudo thorn restart {space} {of}")),
            }),
            _ => fine += 1,
        }
    }
    if f.agents.is_empty() {
        out.push(finding(
            Note,
            "no spaces yet",
            Some("sudo thorn new NAME --host MACHINE"),
        ));
    } else if fine == f.agents.len() {
        out.push(finding(
            Ok,
            format!("{fine} agent(s) of spaces: none failed, none signed out"),
            None,
        ));
    }

    for (name, what) in &f.machines {
        out.push(Finding {
            level: Warn,
            // What went wrong mostly starts with the machine's name itself.
            what: format!(
                "machine {name}: {}",
                what.strip_prefix(&format!("{name}: ")).unwrap_or(what)
            ),
            next: Some(format!("sudo thorn host check {name}")),
        });
    }
    if f.machine_count == 0 {
        out.push(finding(
            Note,
            "no machines yet",
            Some("sudo thorn host add NAME user@address"),
        ));
    } else if f.machines.is_empty() {
        out.push(finding(
            Ok,
            format!("{} machine(s): nothing wrong known", f.machine_count),
            None,
        ));
    }
    out
}

/// The findings as text, and how many are failures.
pub fn shown(found: &[Finding]) -> (String, usize) {
    let mut out = String::new();
    let (mut fails, mut warns) = (0, 0);
    for f in found {
        let mark = match f.level {
            Level::Ok => "ok  ",
            Level::Note => "note",
            Level::Warn => {
                warns += 1;
                "WARN"
            }
            Level::Fail => {
                fails += 1;
                "FAIL"
            }
        };
        let _ = writeln!(out, "  {mark}  {}", f.what);
        if let Some(n) = &f.next {
            let _ = writeln!(out, "        -> {n}");
        }
    }
    let _ = writeln!(
        out,
        "\n{}",
        match (fails, warns) {
            (0, 0) => "nothing wrong found".to_string(),
            (f, w) => format!("{f} failure(s), {w} warning(s)"),
        }
    );
    (out, fails)
}

fn facts(cfg: &Config) -> Result<Facts> {
    let o = ops::overview(false)?;
    let enabled = |unit: &str| {
        sys::output("systemctl", &["is-enabled", unit]).is_ok_and(|s| s.trim() == "enabled")
    };
    let web = enabled(units::WEB);
    let mut wanted = vec![
        units::FIREWALL,
        units::TICK_TIMER,
        units::CERTS_TIMER,
        units::ASKS,
    ];
    if web {
        wanted.extend([units::API, units::WEB]);
    }
    let mut missing: Vec<String> = crate::init_cmd::NEEDED
        .iter()
        .filter(|(p, _)| !sys::which(p))
        .map(|(_, pkg)| pkg.to_string())
        .collect();
    missing.dedup();
    let programs = crate::agents::BUILT_IN
        .iter()
        .filter_map(|id| crate::agents::built_in(id))
        .filter_map(|a| {
            let v = ops::program_view(a.install?).ok()?;
            Some((a.id.to_string(), a.product.to_string(), v.version))
        })
        .collect();
    Ok(Facts {
        missing,
        units: wanted
            .into_iter()
            .map(|u| (u.to_string(), sys::unit_state(u)))
            .collect(),
        firewall: o.hub.firewall_loaded,
        clock: ops::clock_synced(),
        disk: sys::disk_space(Path::new(paths::SPACES_DIR)),
        memory_mb: o.hub.memory_available_mb,
        web,
        https: cfg.web.https(),
        admin_from_anywhere: cfg.inbound.admin_from.is_empty(),
        notify: notify::Notify::load().on(),
        programs,
        agents: o
            .spaces
            .iter()
            .flat_map(|s| {
                s.agents
                    .iter()
                    .map(|a| (s.name.clone(), a.agent.clone(), a.state.clone(), a.stale))
            })
            .collect(),
        machines: o
            .hosts
            .iter()
            .flat_map(|h| {
                [&h.problem, &h.ca_problem, &h.clock]
                    .into_iter()
                    .flatten()
                    .map(|p| (h.name.clone(), p.clone()))
                    .collect::<Vec<_>>()
            })
            .collect(),
        machine_count: o.hosts.len(),
    })
}

/// `text` without what should not travel: e-mail addresses down to a
/// letter and their domain, and every long run of letters, digits, `-`
/// and `_` (a key, a token, a code) down to its first four.
pub fn redacted(text: &str) -> String {
    let text = ops::hide_emails(text);
    let secretish = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let end = rest.find(|c| !secretish(c)).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        // A long word of one case and no digits is a word (a unit's or a
        // file's name); a key mixes them.
        let mixed = word.bytes().any(|b| b.is_ascii_digit())
            && word.bytes().any(|b| b.is_ascii_alphabetic());
        if word.len() >= 24 && mixed {
            out.push_str(&word[..4]);
            out.push('…');
        } else {
            out.push_str(word);
        }
        let skip = after.chars().next().map_or(0, char::len_utf8);
        out.push_str(&after[..skip]);
        rest = &after[skip..];
    }
    out
}

fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "an unknown system".into())
}

fn report(cfg: &Config, f: &Facts) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "\n--- report: read it before you pass it on. It names your spaces and machines \
         and shows the hub's log; e-mail addresses and long keys are cut short. ---"
    );
    let kernel = sys::output("uname", &["-r"]).unwrap_or_default();
    let _ = writeln!(out, "kernel: {}", kernel.trim());
    let _ = writeln!(
        out,
        "web: {} · https: {} · tailscale certificate: {} · capacity: {} · https to anywhere: {}",
        cfg.web
            .listen
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        cfg.web.https(),
        cfg.web.tls_tailscale,
        cfg.capacity,
        cfg.egress.https_anywhere,
    );
    let _ = writeln!(
        out,
        "keep: chats idle {} h · archive {} d · uploads {} d",
        cfg.keep.chat_idle_hours, cfg.keep.archive_days, cfg.keep.upload_days
    );
    for (unit, state) in &f.units {
        let _ = writeln!(out, "unit {unit}: {state}");
    }
    for (space, agent, state, stale) in &f.agents {
        let _ = writeln!(
            out,
            "space {space}: {agent} {state}{}",
            if *stale { " (older thorn)" } else { "" }
        );
    }
    let mut args = vec!["--no-pager", "-o", "short-iso", "-n", "80"];
    for (unit, _) in &f.units {
        args.extend(["-u", unit.as_str()]);
    }
    args.extend(["-u", units::TICK_SERVICE, "-u", units::CERTS_SERVICE]);
    let _ = writeln!(out, "\nthe hub's log, its last lines:");
    match sys::output("journalctl", &args) {
        Ok(log) => out.push_str(&redacted(&sys::for_terminal(&log))),
        Err(e) => {
            let _ = writeln!(out, "(not read: {e:#})");
        }
    }
    out
}

/// `thorn doctor [--report]`. Ends with status 1 when something failed.
pub fn run(with_report: bool) -> Result<()> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    let f = facts(&cfg)?;
    println!(
        "blackthorn {} on {} ({}, {})\n",
        env!("CARGO_PKG_VERSION"),
        sys::hostname(),
        os_name(),
        std::env::consts::ARCH
    );
    let (text, fails) = shown(&findings(&f));
    print!("{text}");
    if with_report {
        print!("{}", report(&cfg, &f));
    } else {
        println!("for someone who helps you: sudo thorn doctor --report > report.txt");
    }
    if fails > 0 {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy() -> Facts {
        Facts {
            units: vec![("blackthorn-firewall.service".into(), "active".into())],
            firewall: true,
            clock: Some(true),
            disk: Some((40 * GB, 100 * GB)),
            memory_mb: Some(4000),
            web: true,
            https: true,
            notify: true,
            programs: vec![
                ("claude".into(), "Claude Code".into(), Some("2.1.0".into())),
                ("codex".into(), "Codex".into(), None),
            ],
            agents: vec![("web".into(), "claude".into(), "running".into(), false)],
            machine_count: 1,
            ..Facts::default()
        }
    }

    #[test]
    fn a_healthy_hub_has_nothing_to_fix() {
        let found = findings(&healthy());
        assert!(found
            .iter()
            .all(|f| matches!(f.level, Level::Ok | Level::Note)));
        // What is not installed and not used is a note with its command.
        let codex = found.iter().find(|f| f.what.starts_with("Codex")).unwrap();
        assert_eq!(codex.level, Level::Note);
        assert_eq!(
            codex.next.as_deref(),
            Some("sudo thorn agent install codex")
        );
        let (text, fails) = shown(&found);
        assert_eq!(fails, 0);
        assert!(text.ends_with("\nnothing wrong found\n"), "{text}");
    }

    #[test]
    fn each_thing_wrong_comes_with_what_to_do() {
        let mut f = healthy();
        f.missing = vec!["tmux".into()];
        f.units
            .push(("blackthorn-web.service".into(), "failed".into()));
        f.firewall = false;
        f.clock = Some(false);
        f.disk = Some((GB / 2, 100 * GB));
        f.memory_mb = Some(120);
        f.https = false;
        f.agents = vec![
            ("web".into(), "claude".into(), "failed".into(), false),
            ("web".into(), "codex".into(), "needs login".into(), false),
            ("nas".into(), "claude".into(), "running".into(), true),
            ("nas".into(), "gemini".into(), "unsupported".into(), false),
        ];
        f.machines = vec![
            ("fig".into(), "its host key changed".into()),
            ("nas".into(), "nas: Permission denied".into()),
        ];
        let found = findings(&f);
        let bad: Vec<&Finding> = found
            .iter()
            .filter(|f| matches!(f.level, Level::Warn | Level::Fail))
            .collect();
        assert!(bad.iter().all(|f| f.next.is_some()), "{bad:#?}");
        let has = |level: Level, part: &str| {
            assert!(
                found
                    .iter()
                    .any(|f| f.level == level && f.what.contains(part)),
                "no {level:?} with {part:?} in {found:#?}"
            )
        };
        has(Level::Fail, "missing programs: tmux");
        has(Level::Fail, "blackthorn-web.service is failed");
        has(Level::Fail, "firewall is not loaded");
        has(Level::Warn, "clock is not kept right");
        has(Level::Fail, "0 GB free");
        has(Level::Warn, "120 MB of memory");
        has(Level::Warn, "without HTTPS");
        has(Level::Fail, "claude of space web failed");
        has(Level::Warn, "codex of space web is not signed in");
        has(
            Level::Warn,
            "claude of space nas still runs the thorn from before",
        );
        has(Level::Warn, "machine fig: its host key changed");
        has(Level::Warn, "machine nas: Permission denied");
        has(
            Level::Warn,
            "gemini of space nas is no longer supported: it does not run",
        );
        // Codex is used by a space now, and still not installed.
        has(Level::Fail, "Codex is not installed, and a space uses it");
        let (text, fails) = shown(&found);
        assert_eq!(fails, 6);
        assert!(text.ends_with("\n6 failure(s), 8 warning(s)\n"), "{text}");
        assert!(text.contains(
            "  FAIL  claude of space web failed\n        -> sudo thorn attach web --agent claude shows \
             why, then: sudo thorn restart web --agent claude\n"
        ));
    }

    #[test]
    fn a_report_carries_no_keys_and_no_addresses_of_people() {
        assert_eq!(
            redacted("token tk_live9aB3xQ7LmN2pR8sT4uV6wY1z for jane@example.com at 10:02"),
            "token tk_l… for j…@example.com at 10:02"
        );
        // Names, paths, times and addresses of machines stay readable.
        for same in [
            "2026-12-25T10:02:11+0000 home-hub thorn[812]: space web-claude started",
            "blackthorn-space@web-claude.service: Main process exited, status=1/FAILURE",
            "/var/lib/blackthorn/spaces/web-claude/.local/share/blackthorn-acp",
            "connect to 100.72.0.3 port 22: Connection refused",
            "anextraordinarilylongwordwithoutdigits",
            "名前 α",
        ] {
            assert_eq!(redacted(same), same);
        }
    }
}
