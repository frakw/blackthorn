//! thorn config show / set: the settings the web UI's Settings page changes.
//! thorn update: install the latest release.
//! thorn tailscale: Tailscale on the hub.

use crate::{ops, sys, units};
use anyhow::Result;

pub fn show() -> Result<()> {
    for s in ops::config_show()? {
        let value = if s.value.is_empty() {
            "(empty)"
        } else {
            &s.value
        };
        println!("{} = {value}\n    {}\n", s.key, s.help);
    }
    let peers = ops::tailnet_peers();
    if !peers.is_empty() {
        println!("Devices on this hub's tailnet:");
        for p in peers {
            let ips: Vec<String> = p.ips.iter().map(|a| a.to_string()).collect();
            println!(
                "  {:<20} {:<36} {}{}",
                p.name,
                ips.join(", "),
                if p.online { "online" } else { "offline" },
                if p.hub { " (this hub)" } else { "" }
            );
        }
    }
    Ok(())
}

/// Goes back to the thorn the last update replaced: its state and
/// settings from then take the place of today's (kept beside them), and
/// it sets itself up as an installer would.
pub fn rollback(yes: bool) -> Result<()> {
    use crate::{paths, sys};
    use std::path::Path;
    sys::require_root()?;
    let dir = Path::new(paths::PREVIOUS_DIR);
    let bin = dir.join("thorn");
    if !bin.is_file() {
        anyhow::bail!(
            "there is no version to go back to: one is kept when an update replaces it (from v0.36 on)"
        );
    }
    let version = std::fs::read_to_string(dir.join("version"))
        .map(|v| v.trim().to_string())
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "the version before".into());
    let when = std::fs::metadata(&bin)
        .and_then(|m| m.modified())
        .map(|t| humantime::format_rfc3339_seconds(t).to_string())
        .unwrap_or_default();
    if !yes {
        println!(
            "This hub runs thorn {}. Kept from before the last update ({when}): {version}.",
            env!("CARGO_PKG_VERSION")
        );
        println!(
            "Going back puts that program in place again, with the spaces, machines, accounts and \
             settings as they were at the update. What changed since is not in them: a space made \
             since keeps its files and its user on the hub but is listed no more, and one deleted \
             since is listed without its files. Chats are not touched."
        );
        println!(
            "Today's state and settings are kept as {0}/state.toml.newer and {0}/config.toml.newer.",
            dir.display()
        );
        println!("Go back with: sudo thorn update --rollback --yes");
        return Ok(());
    }
    if ops::update_running() {
        anyhow::bail!("an update is running; wait for it to end");
    }
    rollback_now()
}

/// Whether the hub answers after an update: this version reads the state
/// and the settings, and its API is up and takes connections.
fn healthy() -> Result<()> {
    crate::ctx::read_only()?;
    let api = crate::units::API;
    let state = crate::sys::unit_state(api);
    if state != "active" {
        anyhow::bail!("{api} is {state}");
    }
    // The web UI is not on every hub: only one that fell counts.
    let web = crate::units::WEB;
    if crate::sys::unit_state(web) == "failed" {
        anyhow::bail!("{web} failed");
    }
    std::os::unix::net::UnixStream::connect(crate::paths::API_SOCKET)
        .map(|_| ())
        .map_err(|e| anyhow::anyhow!("the API takes no connection: {e}"))
}

/// The last step of an update (`thorn _updated`, run by whichever thorn
/// the installer left in place): if the hub does not answer within a
/// minute, the version the update started `from` comes back, with the
/// state and settings it wrote.
pub fn updated(failed: bool, from: &str) -> Result<()> {
    crate::sys::require_root()?;
    let here = env!("CARGO_PKG_VERSION");
    if from == here {
        // The installer never got to replace the program (no download,
        // say): the hub is as it was, and what is kept from an update
        // before this one is not this one's to go back to.
        if failed {
            anyhow::bail!("the update did not work; this hub is still on thorn {here}, as it was");
        }
        println!("thorn {here} is in place");
        return Ok(());
    }
    let mut why = "the installer ended in an error".to_string();
    if !failed {
        for i in 0..20 {
            if i > 0 {
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
            match healthy() {
                Ok(()) => {
                    println!(
                        "thorn {} is in place and the hub answers",
                        env!("CARGO_PKG_VERSION")
                    );
                    return Ok(());
                }
                Err(e) => why = format!("{e:#}"),
            }
        }
    }
    // Only what this very update kept.
    let kept =
        std::fs::read_to_string(std::path::Path::new(crate::paths::PREVIOUS_DIR).join("version"))
            .unwrap_or_default();
    if kept.trim() != format!("thorn {from}") {
        anyhow::bail!(
            "the update did not work ({why}), and thorn {from} was not kept to go back to ({} holds {:?}): \
             see journalctl -u {}",
            crate::paths::PREVIOUS_DIR,
            kept.trim(),
            ops::UPDATE_UNIT
        );
    }
    eprintln!("the update did not work ({why}): going back to thorn {from}");
    rollback_now()?;
    anyhow::bail!("the update did not work ({why}); the hub is back on the version before")
}

fn rollback_now() -> Result<()> {
    use crate::{paths, sys};
    use std::path::Path;
    let dir = Path::new(paths::PREVIOUS_DIR);
    let bin = dir.join("thorn");
    if !bin.is_file() {
        anyhow::bail!("there is no version to go back to");
    }
    let version = std::fs::read_to_string(dir.join("version"))
        .map(|v| v.trim().to_string())
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "the version before".into());
    {
        // Under the state's lock, if this version can read the state at
        // all: nothing writes it meanwhile.
        let _ctx = crate::ctx::Ctx::open().ok();
        for (file, name) in [
            (paths::STATE_FILE, "state.toml"),
            (paths::CONFIG_FILE, "config.toml"),
        ] {
            if let Ok(now) = std::fs::read_to_string(file) {
                sys::write_file(&dir.join(format!("{name}.newer")), &now, 0o600, None)?;
            }
            if let Ok(then) = std::fs::read_to_string(dir.join(name)) {
                sys::write_file(Path::new(file), &then, 0o600, None)?;
            }
        }
    }
    println!("setting up {version}");
    let done = std::process::Command::new(&bin)
        .arg("init")
        .stdin(std::process::Stdio::null())
        .status()?;
    if !done.success() {
        anyhow::bail!(
            "{version} did not set itself up. Today's state and settings are in {}/*.newer",
            dir.display()
        );
    }
    println!("this hub is back on {version}");
    Ok(())
}

pub fn update(check: bool) -> Result<()> {
    let info = ops::update_check();
    if let Some(e) = &info.error {
        anyhow::bail!("{e}");
    }
    let latest = info.latest.clone().unwrap_or_default();
    if !info.newer {
        println!(
            "blackthorn v{} is up to date (latest release: {latest})",
            info.current
        );
        return Ok(());
    }
    println!(
        "blackthorn {latest} is out (this hub runs v{}): {}",
        info.current,
        info.url.as_deref().unwrap_or("")
    );
    if check {
        println!("install it with: sudo thorn update");
        return Ok(());
    }
    let tag = ops::update_start()?;
    println!(
        "updating to {tag} in the background; follow it with: journalctl -u {} -f",
        ops::UPDATE_UNIT
    );
    Ok(())
}

pub fn tailscale_status() -> Result<()> {
    let v = ops::tailscale_view();
    if let Some(b) = &v.busy {
        println!(
            "blackthorn is {b} (journalctl -u {} -f)",
            ops::TAILSCALE_UNIT
        );
    }
    if !v.installed {
        println!("Tailscale is not installed: sudo thorn tailscale install");
        return Ok(());
    }
    println!("Tailscale {}", v.version.as_deref().unwrap_or(""));
    println!(
        "state: {}",
        if v.state.is_empty() {
            "not answering"
        } else {
            &v.state
        }
    );
    if let Some(u) = &v.auth_url {
        println!("sign in at: {u}");
    }
    if let Some(n) = &v.name {
        println!("name: {n}");
    }
    if !v.ips.is_empty() {
        let ips: Vec<String> = v.ips.iter().map(|a| a.to_string()).collect();
        println!("addresses: {}", ips.join(", "));
    }
    if let Some(t) = &v.tailnet {
        println!(
            "tailnet: {t} (coordinated by {})",
            v.control.as_deref().unwrap_or("?")
        );
    }
    if v.state == "Running" {
        println!("devices: {} ({} online)", v.peers, v.online);
    }
    match v.web_url() {
        Some(u) => println!("web interface: {u}"),
        None => println!("web interface: off (sudo thorn tailscale web on)"),
    }
    if let Some(c) = v.console_url() {
        println!("admin console: {c}");
    }
    Ok(())
}

pub fn claude_status() -> Result<()> {
    let v = ops::claude_view()?;
    match &v.version {
        Some(ver) => println!("installed: {ver}"),
        None => println!("not installed (sudo thorn claude install)"),
    }
    if v.running {
        println!(
            "an install is running: journalctl -u {} -f",
            ops::CLAUDE_UNIT
        );
    } else if v.failed {
        println!(
            "the last install failed: journalctl -u {}",
            ops::CLAUDE_UNIT
        );
    }
    Ok(())
}

pub fn claude_install() -> Result<()> {
    ops::claude_install()?;
    println!(
        "installing Claude Code; follow it with: journalctl -u {} -f",
        ops::CLAUDE_UNIT
    );
    Ok(())
}

pub fn antigravity_status() -> Result<()> {
    let v = ops::antigravity_view()?;
    match &v.version {
        Some(ver) => println!("installed: {ver}"),
        None => println!("not installed (sudo thorn antigravity install)"),
    }
    if v.running {
        println!(
            "an install is running: journalctl -u {} -f",
            ops::ANTIGRAVITY_UNIT
        );
    } else if v.failed {
        println!(
            "the last install failed: journalctl -u {}",
            ops::ANTIGRAVITY_UNIT
        );
    }
    Ok(())
}

pub fn antigravity_install() -> Result<()> {
    ops::antigravity_install()?;
    println!(
        "installing Antigravity; follow it with: journalctl -u {} -f",
        ops::ANTIGRAVITY_UNIT
    );
    Ok(())
}

pub fn codex_status() -> Result<()> {
    let v = ops::codex_view()?;
    match &v.version {
        Some(ver) => println!("installed: {ver}"),
        None => println!("not installed (sudo thorn codex install)"),
    }
    if v.running {
        println!(
            "an install is running: journalctl -u {} -f",
            ops::CODEX_UNIT
        );
    } else if v.failed {
        println!("the last install failed: journalctl -u {}", ops::CODEX_UNIT);
    }
    Ok(())
}

pub fn codex_install() -> Result<()> {
    ops::codex_install()?;
    println!(
        "installing Codex; follow it with: journalctl -u {} -f",
        ops::CODEX_UNIT
    );
    Ok(())
}

pub fn tailscale_install() -> Result<()> {
    println!(
        "{}; follow it with: journalctl -u {} -f",
        ops::tailscale_install()?,
        ops::TAILSCALE_UNIT
    );
    println!("then: sudo thorn tailscale up");
    Ok(())
}

/// Starts the sign-in and prints the link once Tailscale has one.
pub fn tailscale_up() -> Result<()> {
    ops::tailscale_up()?;
    for _ in 0..60 {
        let v = ops::tailscale_view();
        if v.state == "Running" {
            println!("the hub is on the tailnet");
            return Ok(());
        }
        if let Some(u) = v.auth_url {
            println!("sign in at: {u}");
            println!("(thorn tailscale status shows when it is done)");
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    println!("no sign-in link yet: journalctl -u {}", ops::TAILSCALE_UNIT);
    Ok(())
}

pub fn set(key: &str, value: &str) -> Result<()> {
    let r = ops::config_set(
        &[(key.to_string(), value.to_string())],
        ops::ssh_client(),
        false,
    )?;
    println!("changed {} and applied it", r.changed.join(", "));
    if let Some(urls) = r.web_moved {
        sys::systemctl(&["try-restart", units::WEB])?;
        println!("the web UI is now on {}", urls.join(" "));
    }
    Ok(())
}
