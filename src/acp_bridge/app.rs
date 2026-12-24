//! The Antigravity app's reach (`agy remote-control serve`), run beside the chats of the hub's page.

use super::*;

/// What the launch file says now: Remote Control's name, if it is on.
pub(super) fn remote_wanted(key: &str) -> Option<String> {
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
pub(super) fn copy_newer(from: &Path, to: &Path) -> Result<()> {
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
pub(super) fn ready_app_home(home: &Path, app: &Path, name: &str) -> Result<()> {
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
pub(super) fn start_remote(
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
pub(super) fn remote_control(
    bin: &str,
    home: &Path,
    workdir: &str,
    key: &str,
    env: &[(String, String)],
) {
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
