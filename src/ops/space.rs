//! Spaces and their agents: making, sharing, renaming and deleting them, their machines and logins there,
//! starting and stopping, and their terminals.

use super::*;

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
pub(super) fn account_exists(name: &str) -> Result<bool> {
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

pub fn logged_in(cfg: &Config, r: &Run) -> bool {
    // An API key the hub's bridge gives it (Antigravity: a Gemini API
    // key, in place of a Google account).
    if let Some(var) = cfg.spec(&r.agent).and_then(|a| a.key_env) {
        if std::fs::read_to_string(r.home().join(acp_bridge::STORE).join(acp_bridge::ENV_FILE))
            .is_ok_and(|t| t.contains(&format!("{var}=")))
        {
            return true;
        }
    }
    match credentials_file(cfg, r) {
        Some(f) => f.exists(),
        None => true,
    }
}

/// Where an agent keeps its sign-in, for the agents blackthorn signs in
/// (Claude Code, Codex; for Antigravity with a Google account, a mark the
/// hub's sign-in leaves once `agy acp --login` succeeds, as Antigravity
/// keeps its own in the system keyring or where it likes).
pub(super) fn credentials_file(cfg: &Config, r: &Run) -> Option<PathBuf> {
    let file = cfg.spec(&r.agent)?.credentials?;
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
pub(super) fn default_logins(h: &Host) -> (Access, Option<Grant>) {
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
        .map(|r| (r.key.clone(), logged_in(&ctx.cfg, r)))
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
pub(super) fn check_agent(cfg: &Config, agent: &str) -> Result<()> {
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
             sudo thorn agent install {}",
            a.product,
            a.id
        );
    }
    Ok(())
}

/// The most agents a space has: each is a Unix user and a program of its
/// own on the hub.
pub const MAX_AGENTS: usize = 12;

/// A key no space or agent has, nor any Unix user or home.
pub(super) fn fresh_key(state: &State) -> String {
    fresh_key_besides(state, &[])
}

pub(super) fn fresh_key_besides(state: &State, also: &[Run]) -> String {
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
pub(super) fn make_run(agent: &str, key: &str, dir: &str) -> Result<Run> {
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
pub(super) fn retire_run(r: &Run, archive: Option<&Path>) -> Result<bool> {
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
/// blackthorn does not sign in starts now). A space may have several of a
/// kind, each signed in to an account of its own: `agent` is the kind
/// ("claude"), or the kind and what to call this one ("claude.work");
/// `account` names it too. Without a name, another of a kind is numbered
/// ("claude.2").
pub fn agent_add(name: &str, agent: &str, account: Option<&str>) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let agent = agent.trim();
    let kind = crate::agents::kind(agent);
    let account = account.or(crate::agents::account(agent));
    check_agent(&ctx.cfg, kind)?;
    if ctx.cfg.drive(kind) == Drive::Command
        && (account.is_some() || ctx.state.space(name)?.has(kind))
    {
        bail!(
            "{name} runs {kind} already (several of a kind are for agents with chats on the hub)"
        );
    }
    let s = ctx.state.space(name)?.clone();
    if s.agents.len() >= MAX_AGENTS {
        bail!("{name} has {MAX_AGENTS} agents already");
    }
    let agent = &s.free_agent_name(kind, account)?;
    let key = fresh_key(&ctx.state);
    let mut r = make_run(agent, &key, &s.rc_name)?;
    // One of several Claudes resumes a conversation of its own (the
    // space's first has the space's).
    if r.kind() == CLAUDE && s.has(CLAUDE) {
        r.conversation = Some(uuid::Uuid::new_v4().to_string());
    }
    let start = logged_in(&ctx.cfg, &r);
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
    // By its own name: "claude" is not "claude.work".
    let Some(r) = s.agents.iter().find(|r| r.agent == agent).cloned() else {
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

/// Gives an agent of a space a name of its own (`to`: "work" makes
/// claude.work), or takes it away (`to` empty: its kind's name, where no
/// other of the kind has it). Its user, home, sign-in and chats stay as
/// they are; only what it is called changes. Returns its name now.
pub fn agent_rename(name: &str, agent: &str, to: &str) -> Result<String> {
    let mut ctx = Ctx::open()?;
    let s = ctx
        .state
        .spaces
        .get_mut(name)
        .with_context(|| format!("no space named {name:?} (thorn ls lists them)"))?;
    let Some(i) = s.agents.iter().position(|r| r.agent == agent) else {
        bail!("{name} runs no {agent} (its agents: {})", s.agents_text());
    };
    let kind = s.agents[i].kind().to_string();
    let to = to.trim();
    let new = if to.is_empty() {
        kind
    } else {
        if !crate::agents::account_ok(to) {
            bail!(
                "an agent's own name is 1 to 20 letters, digits, - or _, starting with a letter or digit: {to:?}"
            );
        }
        format!("{kind}{}{to}", crate::agents::ACCOUNT_SEP)
    };
    if new == agent {
        return Ok(new);
    }
    if s.agents.iter().any(|r| r.agent == new) {
        bail!("this space has {new} already");
    }
    s.agents[i].agent = new.clone();
    ctx.commit()?;
    Ok(new)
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
    // (Each of its Claudes, where it has several.)
    let claudes: Vec<Run> = s.of_kind(CLAUDE).cloned().collect();
    let renamed = s.rc_name != old_rc;
    // (unit, was running, its folder moved)
    let mut units: Vec<(String, bool, bool)> = Vec::new();
    for r in &claudes {
        let unit = paths::space_unit(&r.key);
        let was_running = sys::unit_state(&unit) == "active";
        let move_dir = renamed && r.dir != s.rc_name;
        if move_dir {
            if was_running {
                sys::systemctl(&["stop", &unit])?;
            }
            move_workdir(r, &s.rc_name)?;
            let dir = s.rc_name.clone();
            if let Some(x) = s.agents.iter_mut().find(|x| x.key == r.key) {
                x.dir = dir;
            }
        }
        units.push((unit, was_running, move_dir));
    }
    ctx.state.spaces.remove(old);
    ctx.state.spaces.insert(new.to_string(), s.clone());
    ctx.commit()?;
    drop(ctx);
    let mut restarted = false;
    for (unit, was_running, move_dir) in units {
        if move_dir && was_running {
            sys::systemctl(&["start", &unit])?;
            restarted = true;
        } else if renamed && was_running {
            sys::systemctl(&["restart", &unit])?;
            restarted = true;
        }
    }
    Ok(restarted)
}

/// Renames a space's work folder to `dir`, with Claude Code's project
/// folder for it (its chats) and its trust of the folder. Root acts inside
/// the space's home: it only renames entries there, and refuses links.
pub(super) fn move_workdir(s: &Run, dir: &str) -> Result<()> {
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
pub(super) fn trust_folder(s: &Run, dir: &Path) -> Result<()> {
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
    let (cfg, state) = ctx::read_only()?;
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
            if action != Action::Stop && !logged_in(&cfg, r) {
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
pub(super) fn check_access(host: &str, h: &Host, access: Access) -> Result<()> {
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
    let (cfg, state) = ctx::read_only()?;
    let s = state.space(name)?.pick(agent)?;
    let sock = paths::tmux_socket(&s.key);
    if !sock.exists() {
        bail!("space {name} is not running");
    }
    let screen = capture(&s.key, &sock)?;
    // A bridge's terminal is its log: what the agent's own programs say
    // there can name the account it is signed in with (Antigravity's
    // Remote Control does), and the page is also for those a space is
    // shared with.
    Ok(if cfg.bridged(&s.agent) {
        hide_emails(&screen)
    } else {
        screen
    })
}

/// `text` with each e-mail address down to its first letter and its
/// domain ("j…@example.com"). A systemd unit of a template
/// ("blackthorn-space@web.service") is none.
pub fn hide_emails(text: &str) -> String {
    const UNITS: [&str; 7] = [
        "service", "timer", "socket", "target", "mount", "scope", "slice",
    ];
    let b = text.as_bytes();
    let local = |c: u8| c.is_ascii_alphanumeric() || b"._%+-".contains(&c);
    let domain = |c: u8| c.is_ascii_alphanumeric() || b".-".contains(&c);
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (at, _) in text.match_indices('@') {
        if at < done {
            continue;
        }
        let mut start = at;
        while start > done && local(b[start - 1]) {
            start -= 1;
        }
        let mut end = at + 1;
        while end < b.len() && domain(b[end]) {
            end += 1;
        }
        let host = text[at + 1..end].trim_end_matches(['.', '-']);
        let tld = host.rsplit('.').next().unwrap_or("");
        if start == at
            || !host.contains('.')
            || tld.len() < 2
            || !tld.bytes().all(|c| c.is_ascii_alphabetic())
            || UNITS.contains(&tld)
        {
            continue;
        }
        out.push_str(&text[done..start + 1]);
        out.push('…');
        done = at;
    }
    out.push_str(&text[done..]);
    out
}

/// The text on a tmux pane of the space with this key (its own server, or
/// its sign-in's). As the space's user: see sys::command_as.
pub(super) fn capture(key: &str, sock: &Path) -> Result<String> {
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

pub(super) fn send_keys(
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
