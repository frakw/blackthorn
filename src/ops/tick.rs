//! How each agent stands, and what the hub does for them by itself every minute.

use super::*;

/// How an agent of a space stands: "running", "stopped", "needs login",
/// "failed" (it keeps exiting), "waiting for you" (its terminal asks
/// something), "unsupported" (no such agent any more), or systemd's word.
pub fn agent_state(cfg: &Config, r: &Run) -> String {
    agent_state_in(cfg, r, || sys::unit_state(&paths::space_unit(&r.key)))
}

/// `agent_state`, with systemd's word on its unit from `unit`.
pub(super) fn agent_state_in(cfg: &Config, r: &Run, unit: impl FnOnce() -> String) -> String {
    if !cfg.agent_exists(&r.agent) {
        return "unsupported".into();
    }
    if !logged_in(cfg, r) {
        return "needs login".into();
    }
    // An agent behind the ACP bridge says so itself when it wants signing
    // in (the bridge leaves word).
    if cfg.acp(&r.agent)
        && r.home()
            .join(acp_bridge::STORE)
            .join(acp_bridge::SIGN_IN_FILE)
            .exists()
    {
        return "needs login".into();
    }
    match unit().as_str() {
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
pub(super) fn close_idle_chat(name: &str, s: &Space, r: &Run, hours: u32) {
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
            if r.kind() == CLAUDE && cfg.keep.chat_idle_hours > 0 {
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
            if r.kind() == CLAUDE {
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
