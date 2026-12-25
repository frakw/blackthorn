//! Signing a space's agent in from the hub.

use super::*;

/// A sign-in started for a space: the page to open, and for Codex the
/// one-time code to type there (Claude's page shows a code to paste back
/// instead).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LoginStarted {
    pub url: String,
    #[serde(default)]
    pub code: Option<String>,
    /// It goes on in a terminal the hub shows (`login_screen`,
    /// `login_send`): there is no page to open yet, or none at all.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shown: bool,
}

/// What a sign-in in a terminal the hub shows has on its screen.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LoginShown {
    pub screen: String,
    /// The first link on it, if any.
    #[serde(default)]
    pub url: Option<String>,
    /// Its command ended well: `login_finish` starts the agent.
    #[serde(default)]
    pub done: bool,
}

/// The line a shown sign-in's terminal ends with once its command has
/// ended well (the page watches for it).
pub const SIGNED_IN_LINE: &str = "blackthorn: signed in";
/// The file a shown sign-in leaves beside its socket once its command has
/// ended well.
const DONE_FILE: &str = "done";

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
    if how == SignIn::Shown {
        return shown_login_start(&cfg, &s);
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
            return Ok(LoginStarted {
                url,
                ..Default::default()
            });
        }
    }
    let screen = capture(&s.key, &sock).unwrap_or_default();
    login_cancel(&s.key);
    bail!("claude did not print a sign-in link:\n{}", screen.trim())
}

/// A sign-in command: its program, its arguments, and variables for it.
pub struct LoginCommand {
    pub bin: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// The sign-in command of an agent signed in in a terminal the hub shows:
/// its program, the arguments, and variables for it. The table's (or
/// config.toml's `login`) if it has one; else the agent's program as the
/// space runs it, with what the agent itself said to add when it last
/// started (a sign-in "in a terminal" of its `authMethods`).
pub fn login_command(cfg: &Config, r: &Run) -> Result<LoginCommand> {
    let spec = cfg
        .spec(&r.agent)
        .with_context(|| format!("no agent {} any more", r.agent))?;
    if !spec.bin.is_file() {
        bail!(
            "{} is not installed on the hub{}",
            spec.product,
            if spec.install.is_some() {
                format!(" (Settings, or sudo thorn agent install {})", spec.id)
            } else {
                format!(" ({} is missing)", spec.bin.display())
            }
        );
    }
    if !spec.login.is_empty() {
        return Ok(LoginCommand {
            bin: spec.bin,
            args: spec.login,
            env: Vec::new(),
        });
    }
    let methods = acp_bridge::methods_of(&r.home());
    if let Some(m) = methods.iter().find(|m| m.terminal) {
        let mut args = spec.args.clone();
        args.extend(r.args.iter().cloned());
        args.extend(m.args.iter().cloned());
        return Ok(LoginCommand {
            bin: spec.bin,
            args,
            env: m.env.clone(),
        });
    }
    if methods.is_empty() {
        bail!(
            "{0} has not said how it signs in (it says so when it starts: start the space once), and \
             config.toml names no sign-in command for it ([agents.{0}] login = [...])",
            r.agent
        );
    }
    let names: Vec<&str> = methods.iter().map(|m| m.name.as_str()).collect();
    bail!(
        "{0} offers no sign-in done in a terminal (it offers: {1}); name its sign-in command in \
         config.toml ([agents.{0}] login = [...]), or give it an API key ([agents.{0}] key_env = \"...\")",
        r.agent,
        names.join(", ")
    )
}

/// Starts a sign-in in a terminal the hub shows: the agent's sign-in
/// command as the space's user, in a tmux of its own. `login_screen`
/// reads it and `login_send` types into it; once the command ends well it
/// leaves its mark, and `login_finish` starts the agent. If it ends
/// badly, what it said stays a while for the page to show.
pub(super) fn shown_login_start(cfg: &Config, s: &Run) -> Result<LoginStarted> {
    let LoginCommand {
        bin,
        args,
        env: vars,
    } = login_command(cfg, s)?;
    login_cancel(&s.key);
    let user = paths::unix_user(&s.key);
    let ids = sys::lookup_user(&user).with_context(|| format!("user {user} is missing"))?;
    let sock = paths::login_socket(&s.key);
    let dir = sock.parent().expect("socket has a directory");
    sys::mkdir(Path::new("/run/blackthorn-login"), 0o755)?;
    sys::mkdir(dir, 0o700)?;
    sys::chown(dir, ids.uid, ids.gid)?;
    let home = paths::space_home(&s.key);
    let mut cmd = Command::new("timeout");
    cmd.args(["-k", "2", "30", "runuser", "-u", &user, "--", "env"])
        .args(vars.iter().map(|(k, v)| format!("{k}={v}")))
        .arg(format!("HOME={}", home.display()))
        .arg(format!("BT_LOGIN_DIR={}", dir.display()));
    // The command is given as several words, which tmux runs as they are:
    // one word it would run with the user's shell, which for a space is
    // nologin.
    let status = cmd
        .arg("tmux")
        .arg("-S")
        .arg(&sock)
        .args(["new-session", "-d", "-s", "main", "-x", "160", "-y", "50"])
        .args(["/bin/sh", "-c"])
        .arg(format!(
            "umask 077; \"$@\"; r=$?; echo; if [ $r -eq 0 ]; then : > \"$BT_LOGIN_DIR/{DONE_FILE}\"; \
             echo '{SIGNED_IN_LINE}'; else echo \"blackthorn: the sign-in ended without success (exit $r)\"; fi; \
             sleep 600"
        ))
        .arg("sh")
        .arg(&bin)
        .args(&args)
        .current_dir(s.workdir())
        .status()
        .with_context(|| format!("starting {}", bin.display()))?;
    if !status.success() {
        bail!("could not start {}", bin.display());
    }
    Ok(LoginStarted {
        shown: true,
        ..Default::default()
    })
}

/// What a sign-in in a terminal the hub shows has on its screen now.
pub fn login_screen(name: &str, agent: Option<&str>) -> Result<LoginShown> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?.pick(agent)?.clone();
    let sock = paths::login_socket(&s.key);
    if !sock.exists() {
        bail!("no sign-in is in progress for {name}; start one first");
    }
    let screen = capture(&s.key, &sock).unwrap_or_default();
    let screen = screen.trim_end().to_string();
    Ok(LoginShown {
        url: find_link(&screen),
        done: login_done(&s.key),
        screen,
    })
}

fn login_done(key: &str) -> bool {
    paths::login_socket(key)
        .parent()
        .is_some_and(|d| d.join(DONE_FILE).exists())
}

/// The first https link in what a terminal shows.
pub fn find_link(screen: &str) -> Option<String> {
    screen
        .split_whitespace()
        .map(|w| {
            // Without what stands around it: brackets, quotes, the full
            // stop of its sentence.
            w.trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
                .trim_end_matches(|c: char| !c.is_ascii_alphanumeric() && !"/-_~%=#+&".contains(c))
        })
        .find(|w| w.starts_with("https://") && w.len() > 12 && w.len() <= 2000)
        .map(str::to_string)
}

/// Types into a sign-in's terminal: text (followed by Enter if `enter`),
/// or one special key.
pub fn login_send(
    name: &str,
    agent: Option<&str>,
    text: Option<&str>,
    key: Option<&str>,
    enter: bool,
) -> Result<()> {
    sys::require_root()?;
    let (_, state) = ctx::read_only()?;
    let s = state.space(name)?.pick(agent)?.clone();
    let sock = paths::login_socket(&s.key);
    if !sock.exists() {
        bail!("no sign-in is in progress for {name}; start one first");
    }
    send_keys(&s.key, &sock, text, key, enter)
}

/// Starts a sign-in session for a space: `args` run as the space user, in
/// a tmux of their own (so they outlive this request), in its home.
pub(super) fn login_session(s: &Run, bin: &Path, args: &[&str]) -> Result<PathBuf> {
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
pub(super) fn antigravity_login_start(cfg: &Config, s: &Run) -> Result<LoginStarted> {
    if !cfg.antigravity_bin.is_file() {
        bail!(
            "Antigravity is not installed on the hub (Settings, or sudo thorn agent install antigravity)"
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
            return Ok(LoginStarted {
                url,
                ..Default::default()
            });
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
pub(super) fn codex_login_start(cfg: &Config, s: &Run) -> Result<LoginStarted> {
    if !cfg.codex_bin.is_file() {
        bail!("Codex is not installed on the hub (Settings, or sudo thorn agent install codex)");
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
        shown: false,
    })
}

/// Signs a Codex space in with an OpenAI API key (`codex login
/// --with-api-key`, the key on its standard input), then starts it.
pub fn login_api_key(name: &str, agent: Option<&str>, api_key: &str) -> Result<()> {
    sys::require_root()?;
    let (cfg, state) = ctx::read_only()?;
    let space = state.space(name)?.clone();
    // The space's agents that a key signs in: the one named, or its only one.
    let keyed: Vec<(Run, crate::agents::AgentSpec)> = space
        .agents
        .iter()
        .filter(|r| agent.map_or(true, |a| space.run(a).is_some_and(|x| x.key == r.key)))
        .filter_map(|r| Some((r.clone(), cfg.spec(&r.agent)?)))
        .filter(|(_, spec)| spec.takes_key())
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
    let Some((s, spec)) = keyed.into_iter().next() else {
        bail!("no agent of space {name} signs in with an API key");
    };
    if spec.sign_in == SignIn::GoogleLink {
        return antigravity_api_key(name, &s, api_key);
    }
    if spec.sign_in == SignIn::Shown {
        return env_api_key(name, &s, &spec, api_key);
    }
    let api_key = api_key.trim();
    if api_key.len() < 20 || api_key.len() > 512 || !api_key.chars().all(|c| c.is_ascii_graphic()) {
        bail!("that does not look like an OpenAI API key");
    }
    if !cfg.codex_bin.is_file() {
        bail!("Codex is not installed on the hub (Settings, or sudo thorn agent install codex)");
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
pub(super) fn antigravity_api_key(name: &str, r: &Run, api_key: &str) -> Result<()> {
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

/// Signs an ACP agent's space in with an API key: the key in the variable
/// the table names, for the agent's environment (the bridge's ENV_FILE);
/// then (re)starts it.
pub(super) fn env_api_key(
    name: &str,
    r: &Run,
    spec: &crate::agents::AgentSpec,
    api_key: &str,
) -> Result<()> {
    let var = spec.key_env.as_deref().context("it takes no API key")?;
    let api_key = api_key.trim();
    if api_key.len() < 20 || api_key.len() > 512 || !api_key.chars().all(|c| c.is_ascii_graphic()) {
        bail!("that does not look like an API key");
    }
    if acp_bridge::env_lines(&format!("{var}=x")).is_empty() {
        bail!("{var} is not a variable a space may be given");
    }
    login_cancel(&r.key);
    write_as_space(
        &r.key,
        acp_bridge::STORE,
        acp_bridge::ENV_FILE,
        &format!("{var}={api_key}\n"),
    )?;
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
    const KNOWN: [&str; 9] = [
        "claude.ai",
        "claude.com",
        "anthropic.com",
        "openai.com",
        "chatgpt.com",
        "google.com",
        "antigravity.google",
        "x.ai",
        "opencode.ai",
    ];
    let host = host.to_ascii_lowercase();
    KNOWN
        .iter()
        .any(|k| host == *k || host.ends_with(&format!(".{k}")))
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
    let (cfg, _) = ctx::read_only()?;
    let how = cfg.spec(&s.agent).map(|a| a.sign_in).unwrap_or_default();
    // In a terminal the hub shows: its command has ended well, or not yet.
    if how == SignIn::Shown {
        if !login_done(&s.key) {
            bail!("the sign-in has not finished yet: answer what its terminal asks");
        }
        login_cancel(&s.key);
        start_after_login(name, &s.agent)?;
        return Ok(());
    }
    let creds = credentials_file(&cfg, &s).context("this agent signs in on its own terminal")?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bridges_terminal_names_no_account() {
        assert_eq!(
            hide_emails("remote control: signed in as jane.doe+x@example.co.uk, ready"),
            "remote control: signed in as j…@example.co.uk, ready"
        );
        assert_eq!(
            hide_emails("a@b.io and <Bob_1@mail.example.com>."),
            "a…@b.io and <B…@mail.example.com>."
        );
        // What is no address stays as it is.
        for same in [
            "git@github.com:me/repo.git is an address too",
            "user@host",
            "@mention and 5 @ 3",
            "ssh t1 uptime",
            "blackthorn-space@web-claude.service: Main process exited",
            "",
            "名前@例え",
        ] {
            let hidden = hide_emails(same);
            if same.starts_with("git@") {
                assert_eq!(hidden, "g…@github.com:me/repo.git is an address too");
            } else {
                assert_eq!(hidden, same);
            }
        }
    }

    #[test]
    fn the_link_a_sign_in_shows() {
        let screen = "To sign in, open this page and enter the code:\n\n  https://accounts.x.ai/device\n\n  Code: WXYZ-1234\n";
        assert_eq!(
            find_link(screen).as_deref(),
            Some("https://accounts.x.ai/device")
        );
        assert_eq!(
            find_link("Go to (https://example.com/a?b=c&d=e#f). Then wait").as_deref(),
            Some("https://example.com/a?b=c&d=e#f")
        );
        assert_eq!(find_link("see http://example.com/x or https://"), None);
        assert_eq!(find_link(""), None);
        // The hub knows the makers' own sign-in addresses.
        for known in [
            "accounts.x.ai",
            "x.ai",
            "opencode.ai",
            "auth.openai.com",
            "claude.ai",
        ] {
            assert!(login_host_known(known), "{known}");
        }
        for other in ["x.ai.example.com", "notx.ai", "opencode.ai.evil.test"] {
            assert!(!login_host_known(other), "{other}");
        }
    }
}
