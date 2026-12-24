//! Logging in: passwords and codes, passkeys, sessions, the unlock for typing, and the fresh code some operations ask for.

use super::*;

pub(super) fn login(
    server: &Mutex<Server>,
    user: &str,
    password: &str,
    code: &str,
    chat: bool,
    req: &Request,
    now: u64,
) -> Result<serde_json::Value> {
    check_password_and_code(server, user, password, code, req.client, now)?;
    let mut s = server.lock().expect("lock");
    let mut v = new_session(&mut s, user, now, req, "password");
    // Asked at the login: one code for both, as a code works once.
    if chat {
        let (token, _) = new_unlock(&mut s, user, now, req);
        v["chat"] = serde_json::json!(token);
    }
    Ok(v)
}

/// A chat unlock for this browser: its token and how long it lasts.
pub(super) fn new_unlock(s: &mut Server, user: &str, now: u64, req: &Request) -> (String, u64) {
    let token = webauth::random_token();
    s.unlocks.insert(
        token_key(&token),
        Session {
            id: webauth::hex(&webauth::random_bytes::<8>()),
            user: user.to_string(),
            csrf: String::new(),
            created: now,
            last_seen: now,
            how: "chat".into(),
            agent: agent_of(req.agent.as_deref()),
            ip: req.client,
            login_ip: req.client,
        },
    );
    let life = s.lifetime(now);
    s.save(now, true);
    (token, life)
}

/// Password and a code, counting failures per account and address.
pub(super) fn check_password_and_code(
    server: &Mutex<Server>,
    user: &str,
    password: &str,
    code: &str,
    client: Option<IpAddr>,
    now: u64,
) -> Result<()> {
    let keys = [format!("user:{user}"), format!("ip:{}", show(client))];
    {
        let mut s = server.lock().expect("lock");
        for k in &keys {
            if let Some((n, until)) = s.failures.get(k) {
                if *n >= MAX_FAILURES && now < *until {
                    bail!(
                        "too many failed logins; try again in {} minutes",
                        (until - now).div_ceil(60)
                    );
                }
            }
        }
        // Counted as a failure before it is checked, and forgiven if it
        // was right: tries sent all at once count too.
        for k in &keys {
            let e = s.failures.entry(k.clone()).or_insert((0, 0));
            // Old failures are forgotten once their time has passed,
            // however few: typing errors weeks apart do not add up.
            if now >= e.1 {
                *e = (0, 0);
            }
            e.0 += 1;
            e.1 = now + LOCKOUT;
        }
    }
    let ok = check_login(user, password, code, now);
    let mut s = server.lock().expect("lock");
    if let Err(e) = ok {
        // The same answer whatever was wrong, but a clock that is off.
        if let Some(said) = e.downcast_ref::<CodeSaid>() {
            bail!(said.to_string());
        }
        bail!("wrong account, password or code");
    }
    for k in keys {
        s.failures.remove(&k);
    }
    Ok(())
}

pub(super) fn new_session(
    s: &mut Server,
    user: &str,
    now: u64,
    req: &Request,
    how: &str,
) -> serde_json::Value {
    let token = webauth::random_token();
    let csrf = webauth::random_token();
    s.sessions.insert(
        token_key(&token),
        Session {
            id: webauth::hex(&webauth::random_bytes::<8>()),
            user: user.to_string(),
            csrf: csrf.clone(),
            created: now,
            last_seen: now,
            how: how.into(),
            agent: agent_of(req.agent.as_deref()),
            ip: req.client,
            login_ip: req.client,
        },
    );
    let life = s.lifetime(now);
    s.save(now, true);
    serde_json::json!({ "token": token, "csrf": csrf, "user": user, "max_age": life })
}

/// The account's logins and chat unlocks, newest use first.
pub(super) fn session_list(
    s: &mut Server,
    user: &str,
    token: Option<&str>,
    chat: Option<&str>,
    now: u64,
) -> Vec<SessionView> {
    let (life, idle) = s.limits(now);
    let mine = token.map(token_key);
    let chat = chat.map(token_key);
    let view = |k: &String, x: &Session, is_chat: bool| {
        let (browser, os, device) = webauth::describe_agent(&x.agent);
        let idle_end = match idle {
            Some(i) if !is_chat => x.last_seen + i,
            _ => u64::MAX,
        };
        SessionView {
            id: x.id.clone(),
            chat: is_chat,
            how: x.how.clone(),
            browser,
            os,
            device,
            agent: x.agent.clone(),
            ip: x.ip,
            login_ip: x.login_ip,
            created: x.created,
            last_seen: x.last_seen,
            expires: (x.created + life).min(idle_end),
            current: Some(k)
                == if is_chat {
                    chat.as_ref()
                } else {
                    mine.as_ref()
                },
        }
    };
    let mut v: Vec<SessionView> = s
        .sessions
        .iter()
        .filter(|(_, x)| x.user == user)
        .map(|(k, x)| view(k, x, false))
        .chain(
            s.unlocks
                .iter()
                .filter(|(_, x)| x.user == user)
                .map(|(k, x)| view(k, x, true)),
        )
        .collect();
    v.sort_by_key(|x| (std::cmp::Reverse(x.current), std::cmp::Reverse(x.last_seen)));
    v
}

/// The hub's WebAuthn identity: its HTTPS name and the origins of its pages.
pub(super) fn site() -> Result<(String, Vec<String>)> {
    let (cfg, _) = ctx::read_only()?;
    if !cfg.web.https() {
        bail!("passkeys need the web UI on HTTPS (see: thorn web https)");
    }
    Ok((cfg.web.name.clone(), crate::tls::origins(&cfg.web)))
}

pub(super) fn passkey_begin(
    server: &Mutex<Server>,
    purpose: &str,
    user: Option<&str>,
    now: u64,
) -> Result<serde_json::Value> {
    let (rp_id, _) = site()?;
    let mut credentials = Vec::new();
    if let Some(u) = user {
        let users = Users::load(Path::new(paths::WEB_USERS_FILE))?;
        let acct = users.users.get(u).context("account removed")?;
        credentials = acct.passkeys.iter().map(|p| p.id.clone()).collect();
        if purpose == "step_up" && credentials.is_empty() {
            bail!("this account has no passkey; use a code from your authenticator app");
        }
    }
    let challenge = crate::webauthn::b64(&webauth::random_bytes::<32>());
    {
        let mut s = server.lock().expect("lock");
        s.challenges.retain(|_, c| c.2 > now);
        if s.challenges.len() > 1000 {
            bail!("too many passkey requests at once; try again in a few minutes");
        }
        s.challenges.insert(
            challenge.clone(),
            (
                purpose.to_string(),
                user.map(String::from),
                now + CHALLENGE_TTL,
            ),
        );
    }
    let user_name = user.unwrap_or("").to_string();
    let user_id = if user_name.is_empty() {
        String::new()
    } else {
        use sha2::Digest;
        let h = sha2::Sha256::digest(format!("blackthorn:{user_name}").as_bytes());
        crate::webauthn::b64(&h[..16])
    };
    json(crate::webauthn::Options {
        challenge,
        rp_id,
        rp_name: format!("blackthorn on {}", sys::hostname()),
        user_id,
        user_name,
        credentials,
    })
}

/// Takes back the challenge an answer carries, if it was handed out for
/// this purpose (and account) and has not expired. Each works once.
pub(super) fn take_challenge(
    server: &Mutex<Server>,
    answer: &crate::webauthn::Answer,
    purpose: &str,
    user: Option<&str>,
    now: u64,
) -> Result<String> {
    let client = crate::webauthn::unb64(&answer.client_data)?;
    let v: serde_json::Value = serde_json::from_slice(&client).context("clientDataJSON")?;
    let ch = v["challenge"]
        .as_str()
        .unwrap_or("")
        .trim_end_matches('=')
        .to_string();
    let mut s = server.lock().expect("lock");
    match s.challenges.remove(&ch) {
        Some((p, u, until)) if p == purpose && u.as_deref() == user && until > now => Ok(ch),
        _ => bail!("the passkey request expired or was already used; try again"),
    }
}

pub(super) fn passkey_login(
    server: &Mutex<Server>,
    answer: &crate::webauthn::Answer,
    req: &Request,
    now: u64,
) -> Out {
    let ip_key = format!("ip:{}", show(req.client));
    {
        let mut s = server.lock().expect("lock");
        if let Some((n, until)) = s.failures.get(&ip_key) {
            if *n >= MAX_FAILURES && now < *until {
                let mins = (until - now).div_ceil(60);
                return (
                    Err(anyhow::anyhow!(
                        "too many failed logins; try again in {mins} minutes"
                    )),
                    None,
                );
            }
        }
        // Counted before it is checked (see check_password_and_code).
        let f = s.failures.entry(ip_key.clone()).or_insert((0, 0));
        if now >= f.1 && f.0 >= MAX_FAILURES {
            *f = (0, 0);
        }
        f.0 += 1;
        f.1 = now + LOCKOUT;
    }
    let r = (|| -> Result<String> {
        let ch = take_challenge(server, answer, "login", None, now)?;
        let (rp_id, origins) = site()?;
        let site = crate::webauthn::Site {
            rp_id: &rp_id,
            origins: &origins,
        };
        let path = Path::new(paths::WEB_USERS_FILE);
        let _lock = Users::lock(path)?;
        let mut users = Users::load(path)?;
        let id = answer.id.trim_end_matches('=');
        let (name, u) = users
            .users
            .iter_mut()
            .find(|(_, u)| u.passkeys.iter().any(|p| p.id == id))
            .context("this passkey is not registered here")?;
        let name = name.clone();
        let pk = u.passkeys.iter_mut().find(|p| p.id == id).expect("found");
        pk.counter = crate::webauthn::verify(answer, &ch, &site, pk)?;
        users.save(path)?;
        Ok(name)
    })();
    let mut s = server.lock().expect("lock");
    match r {
        Ok(user) => {
            s.failures.remove(&ip_key);
            eprintln!("api: {user} logged in with a passkey");
            (
                Ok(new_session(&mut s, &user, now, req, "passkey")),
                Some(user),
            )
        }
        Err(e) => (Err(e), None),
    }
}

/// A fresh TOTP code, or a passkey answer (JSON), for an operation that
/// can do harm.
pub(super) fn check_step_up(
    server: &Mutex<Server>,
    user: &str,
    code: &str,
    now: u64,
) -> Result<()> {
    // Counted like logins: a login (a stolen cookie, say) must not be able
    // to guess its way to a code.
    let key = format!("step:{user}");
    {
        let mut s = server.lock().expect("lock");
        let e = s.failures.entry(key.clone()).or_insert((0, 0));
        if e.0 >= MAX_FAILURES && now < e.1 {
            bail!(
                "too many wrong codes; try again in {} minutes",
                (e.1 - now).div_ceil(60)
            );
        }
        if now >= e.1 {
            *e = (0, 0);
        }
        e.0 += 1;
        e.1 = now + LOCKOUT;
    }
    let r = step_up_answer(server, user, code, now);
    if r.is_ok() {
        server.lock().expect("lock").failures.remove(&key);
    }
    r
}

pub(super) fn step_up_answer(
    server: &Mutex<Server>,
    user: &str,
    code: &str,
    now: u64,
) -> Result<()> {
    if !code.trim_start().starts_with('{') {
        return check_code(user, code, now);
    }
    let answer: crate::webauthn::Answer = serde_json::from_str(code).context("passkey answer")?;
    let ch = take_challenge(server, &answer, "step_up", Some(user), now)?;
    let (rp_id, origins) = site()?;
    let site = crate::webauthn::Site {
        rp_id: &rp_id,
        origins: &origins,
    };
    let path = Path::new(paths::WEB_USERS_FILE);
    let _lock = Users::lock(path)?;
    let mut users = Users::load(path)?;
    let u = users.users.get_mut(user).context("account removed")?;
    let id = answer.id.trim_end_matches('=');
    let pk = u
        .passkeys
        .iter_mut()
        .find(|p| p.id == id)
        .context("that passkey is not one of this account's")?;
    pk.counter = crate::webauthn::verify(&answer, &ch, &site, pk)?;
    users.save(path)
}

/// Password, then a TOTP code or one unused recovery code.
pub(super) fn check_login(user: &str, password: &str, code: &str, now: u64) -> Result<()> {
    let path = Path::new(paths::WEB_USERS_FILE);
    let _lock = Users::lock(path)?;
    let mut users = Users::load(path)?;
    let Some(u) = users.users.get_mut(user) else {
        // Spend the same time as a real check, so timing does not tell
        // which accounts exist.
        static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let dummy =
            DUMMY.get_or_init(|| webauth::hash_password("dummy password").unwrap_or_default());
        let _ = webauth::verify_password(password, dummy);
        bail!("no such account");
    };
    if !webauth::verify_password(password, &u.password) {
        bail!("wrong password");
    }
    if let Some(step) = webauth::verify_totp(&u.totp_secret, code, now, u.last_step) {
        u.last_step = step;
        users.save(path)?;
        return Ok(());
    }
    // Told only after the password was right, and only for a code that is
    // right at another time: someone who has both is no stranger.
    if let Some(secs) = webauth::totp_skew(&u.totp_secret, code, now) {
        eprintln!("api: {user} gave a code {secs} s off the hub's clock");
        return Err(CodeSaid(webauth::skew_message(secs)).into());
    }
    if webauth::totp_used(&u.totp_secret, code, now, u.last_step) {
        return Err(CodeSaid(webauth::CODE_USED.into()).into());
    }
    let code = code.trim().to_ascii_lowercase();
    if let Some(i) = u
        .recovery
        .iter()
        .position(|h| webauth::verify_password(&code, h))
    {
        u.recovery.remove(i);
        let left = u.recovery.len();
        users.save(path)?;
        eprintln!("api: {user} used a recovery code ({left} left)");
        return Ok(());
    }
    bail!("wrong code")
}

/// A fresh TOTP code for an operation that can do harm.
pub(super) fn check_code(user: &str, code: &str, now: u64) -> Result<()> {
    let path = Path::new(paths::WEB_USERS_FILE);
    let _lock = Users::lock(path)?;
    let mut users = Users::load(path)?;
    let u = users.users.get_mut(user).context("account removed")?;
    match webauth::verify_totp(&u.totp_secret, code, now, u.last_step) {
        Some(step) => {
            u.last_step = step;
            users.save(path)
        }
        None => match webauth::totp_skew(&u.totp_secret, code, now) {
            Some(secs) => bail!(webauth::skew_message(secs)),
            None if webauth::totp_used(&u.totp_secret, code, now, u.last_step) => {
                bail!(webauth::CODE_USED)
            }
            None => bail!("this needs a fresh code from your authenticator app"),
        },
    }
}

/// What is wrong with a code that is right but cannot be taken: used
/// already, or right for another time than the hub's. Said as it is, as
/// only someone with the password and the authenticator gets this far.
#[derive(Debug)]
pub(super) struct CodeSaid(String);

impl std::fmt::Display for CodeSaid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CodeSaid {}
