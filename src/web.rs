//! `thorn _web`: the web UI. Runs as the unprivileged blackthorn-web user,
//! renders pages, and forwards every request to the root API with the
//! browser's session token. It holds no secrets and can do nothing the API
//! does not allow a logged-in user to do.
//!
//! Pages are plain HTML forms (they work without JavaScript); a small script
//! refreshes the map and the terminal view. Strict CSP, no inline script or
//! style, no third-party anything.

use crate::agents::{Remote, SignIn};
use crate::api::{self, Op, Request, Response};
use crate::http;
use crate::i18n::{nt, t, tr, trt};
use crate::map::{self, esc};
use crate::notify::NotifyView;
use crate::ops::{
    self, Action, Chat, ConfigChange, HostView, MachineView, NewSpace, Overview, Peer, Scan,
    Setting, SpaceView, SPECIAL_KEYS,
};
use crate::webauth::url_encode;
use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

const CSS: &str = include_str!("assets/app.css");
const JS: &str = include_str!("assets/app.js");
/// The new view of a Codex or Antigravity chat, made from web/chat.jsx
/// (`npm run build` there), and the licenses of what is in it.
const CHAT_JS: &str = include_str!("assets/chat.js");
const CHAT_LICENSES: &str = include_str!("assets/chat-licenses.txt");
const COOKIE: &str = "bt_session";
/// Lets this browser type into chats (see Op::ChatUnlock).
const CHAT_COOKIE: &str = "bt_chat";
/// This browser shows Codex and Antigravity chats in the new view.
const VIEW_COOKIE: &str = "bt_chat_view";

thread_local! {
    /// This request's User-Agent and chat-unlock token, sent along to the
    /// API with every call made for it.
    /// The request asked for the new chat view (VIEW_COOKIE).
    static NEW_VIEW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static META: std::cell::RefCell<(Option<String>, Option<String>)> =
        const { std::cell::RefCell::new((None, None)) };
    /// This request's Accept-Language, for i18n::pick.
    static ACCEPT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The hub's default language (`web.language`), for pages before a login:
/// from the API at start, and from each logged-in request after.
static HUB_LANG: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());

fn hub_lang() -> String {
    HUB_LANG.read().map(|l| l.clone()).unwrap_or_default()
}

fn set_hub_lang(l: &str) {
    if let Ok(mut h) = HUB_LANG.write() {
        if *h != l {
            *h = l.to_string();
        }
    }
}

/// Sets the language of what this request renders: the account's choice
/// (None before a login), else the hub's default, else the browser's.
fn use_lang(account: Option<&str>) {
    let hub = hub_lang();
    let lang = ACCEPT.with(|a| crate::i18n::pick(account, Some(&hub), a.borrow().as_deref()));
    crate::i18n::set(lang);
}

/// A request to the API, with this browser's User-Agent and chat token.
fn request(token: Option<String>, csrf: Option<String>, client: Option<IpAddr>, op: Op) -> Request {
    let (agent, chat) = META.with(|m| m.borrow().clone());
    Request {
        token,
        csrf,
        client,
        agent,
        chat,
        op,
    }
}

/// What the API tells the web process at start: where to listen, and the
/// certificate for HTTPS.
fn web_config() -> Result<(Vec<SocketAddr>, Option<crate::tls::Material>)> {
    let cfg = api::call(&request(None, None, None, Op::WebConfig))?;
    if !cfg.ok {
        anyhow::bail!("{}", cfg.error.unwrap_or_default());
    }
    let listen: Vec<SocketAddr> =
        serde_json::from_value(cfg.data.get("listen").cloned().unwrap_or_default())
            .context("reading the web config from the API")?;
    let tls = serde_json::from_value(cfg.data.get("tls").cloned().unwrap_or_default())
        .context("reading the TLS settings from the API")?;
    if let Some(l) = cfg.data.get("lang").and_then(|l| l.as_str()) {
        set_hub_lang(l);
    }
    Ok((listen, tls))
}

/// Served over HTTPS (so passkeys can be offered).
static HTTPS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn https() -> bool {
    HTTPS.get().copied().unwrap_or(false)
}

pub fn serve() -> Result<()> {
    let (listen, material) = web_config()?;
    let _ = HTTPS.set(material.is_some());
    if listen.is_empty() {
        anyhow::bail!("web.listen is empty in /etc/blackthorn/config.toml");
    }
    let tls: Option<http::Tls> = match &material {
        Some(m) => Some(std::sync::Arc::new(std::sync::RwLock::new(
            http::tls_config(&m.cert, &m.key)?,
        ))),
        None => None,
    };
    // A renewed certificate is picked up within ten minutes.
    if let (Some(tls), Some(mut current)) = (tls.clone(), material.clone()) {
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(600));
            let Ok((_, Some(m))) = web_config() else {
                continue;
            };
            if m == current {
                continue;
            }
            match http::tls_config(&m.cert, &m.key) {
                Ok(c) => {
                    *tls.write().expect("tls lock") = c;
                    eprintln!("blackthorn web: certificate renewed");
                    current = m;
                }
                Err(e) => eprintln!("blackthorn web: the new certificate is not usable: {e:#}"),
            }
        });
    }
    let mut handles = Vec::new();
    for addr in listen {
        match &material {
            Some(m) => eprintln!(
                "blackthorn web: listening on {addr} for https://{}:{}/",
                m.name,
                addr.port()
            ),
            None => eprintln!("blackthorn web: listening on http://{addr}/"),
        }
        let tls = tls.clone();
        handles.push(std::thread::spawn(move || http::serve(addr, tls, handle)));
    }
    for h in handles {
        match h.join() {
            Ok(Err(e)) => return Err(e),
            Err(_) => anyhow::bail!("listener thread panicked"),
            Ok(Ok(())) => {}
        }
    }
    Ok(())
}

// ------------------------------------------------------------- plumbing

struct Ctx {
    token: Option<String>,
    client: Option<IpAddr>,
    csrf: String,
    user: String,
    /// The page's path, to mark where you are in the menu.
    path: String,
    /// The account can step up with a passkey (on HTTPS).
    passkey: bool,
    /// This login's id (see Op::SessionList).
    session: String,
    /// This browser may type into chats.
    chat: bool,
    /// A hub admin (machines, settings, every space).
    admin: bool,
    /// The account's language setting ("auto" or a code).
    lang: String,
}

enum Reply {
    Html(u16, String),
    Json(u16, String),
    Text(String),
    Svg(String),
    Asset(&'static str, &'static str),
    Redirect(String, Option<String>),
    /// A file to save: its type, name and contents.
    Download(&'static str, String, String),
    /// A picture of a chat's: its type and contents.
    Picture(&'static str, Vec<u8>),
}

fn handle(req: http::Request) -> http::Response {
    let client = Some(req.remote);
    let secure = req.secure;
    let method = if req.method == "HEAD" {
        "GET"
    } else {
        req.method.as_str()
    };
    let (path, query) = req.target.split_once('?').unwrap_or((&req.target, ""));
    let query = parse_form(query);
    let token = cookie(&req, COOKIE);
    let agent = req.header("User-Agent").next().map(String::from);
    META.with(|m| *m.borrow_mut() = (agent, cookie(&req, CHAT_COOKIE)));
    NEW_VIEW.with(|v| v.set(raw_cookie(&req, VIEW_COOKIE).as_deref() == Some("new")));
    ACCEPT.with(|a| *a.borrow_mut() = req.header("Accept-Language").next().map(String::from));
    UNLOCK_SHOWN.with(|u| u.set(false));
    use_lang(None);
    let form = if method == "POST" {
        parse_form(&req.body)
    } else {
        HashMap::new()
    };

    let began = std::time::Instant::now();
    let reply = route(method, path, &query, &form, token, client);
    let took = began.elapsed();
    // A chat is redrawn often; a picture sent in it never changes.
    let cache = match reply {
        Reply::Picture(..) => "private, max-age=3600",
        // Large; its address changes with it (chat_script).
        _ if path == "/static/chat.js" => "private, max-age=604800",
        // Asked for under an address that changes when the file does
        // (`stamp`): kept for as long as the browser likes.
        _ if path.starts_with("/static/") && query.contains_key("v") => {
            "private, max-age=31536000, immutable"
        }
        _ => "no-store",
    };
    let mut headers: Vec<(String, String)> = [
        ("Content-Security-Policy", "default-src 'none'; img-src 'self' data:; style-src 'self'; script-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"),
        ("X-Content-Type-Options", "nosniff"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Frame-Options", "DENY"),
        ("Cache-Control", cache),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let mut add = |k: &str, v: &str| headers.push((k.to_string(), v.to_string()));
    let (status, body) = match reply {
        Reply::Html(code, html) => {
            add("Content-Type", "text/html; charset=utf-8");
            (code, html.into_bytes())
        }
        Reply::Json(code, j) => {
            add("Content-Type", "application/json");
            (code, j.into_bytes())
        }
        Reply::Text(t) => {
            add("Content-Type", "text/plain; charset=utf-8");
            (200, t.into_bytes())
        }
        Reply::Svg(s) => {
            add("Content-Type", "image/svg+xml");
            (200, s.into_bytes())
        }
        Reply::Asset(kind, body) => {
            add("Content-Type", kind);
            (200, body.as_bytes().to_vec())
        }
        Reply::Download(kind, name, body) => {
            add("Content-Type", kind);
            // The name is plain ASCII (export::file_name).
            add(
                "Content-Disposition",
                &format!("attachment; filename=\"{}\"", name.replace(['"', '\\'], "")),
            );
            (200, body.into_bytes())
        }
        Reply::Picture(kind, body) => {
            add("Content-Type", kind);
            (200, body)
        }
        Reply::Redirect(to, set_cookie) => {
            add("Location", &to);
            // Several cookies are separated by a newline.
            for c in set_cookie.iter().flat_map(|c| c.lines()) {
                // Over HTTPS the browser must never send it over plain HTTP.
                add(
                    "Set-Cookie",
                    &if secure {
                        format!("{c}; Secure")
                    } else {
                        c.to_string()
                    },
                );
            }
            (303, Vec::new())
        }
    };
    // What went wrong or took long, for the journal: the path alone (no
    // query, nothing of what was sent or answered).
    if status >= 500 || took.as_millis() >= 1000 {
        eprintln!(
            "web: {method} {path}: {status}, {} ms, {} bytes",
            took.as_millis(),
            body.len()
        );
    }
    http::Response {
        status,
        headers,
        body,
    }
}

/// A cookie that is one of the hub's tokens.
fn cookie(req: &http::Request, name: &str) -> Option<String> {
    raw_cookie(req, name).filter(|v| v.len() == 64 && v.chars().all(|c| c.is_ascii_hexdigit()))
}

fn raw_cookie(req: &http::Request, name: &str) -> Option<String> {
    req.header("Cookie")
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

pub fn parse_form(s: &str) -> HashMap<String, String> {
    s.split('&')
        .filter(|kv| !kv.is_empty())
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            Some((url_decode(k)?, url_decode(v)?))
        })
        .collect()
}

fn url_decode(s: &str) -> Option<String> {
    let s = s.replace('+', " ");
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn call(c: &Ctx, op: Op) -> Result<Response> {
    api::call(&request(
        c.token.clone(),
        Some(c.csrf.clone()),
        c.client,
        op,
    ))
}

/// Calls the API and decodes the data, or returns its error message.
fn get<T: DeserializeOwned>(c: &Ctx, op: Op) -> std::result::Result<T, String> {
    match call(c, op) {
        Ok(r) if r.ok => serde_json::from_value(r.data).map_err(|e| e.to_string()),
        Ok(r) => Err(r.error.unwrap_or_else(|| "failed".into())),
        Err(e) => Err(format!("{e:#}")),
    }
}

/// Back to a page with a message. The message goes in the query, before
/// any #anchor, or the server would never see it.
fn back(to: &str, r: std::result::Result<String, String>) -> Reply {
    let (path, anchor) = match to.split_once('#') {
        Some((p, a)) => (p, format!("#{a}")),
        None => (to, String::new()),
    };
    let sep = if path.contains('?') { '&' } else { '?' };
    let (k, m) = match r {
        Ok(m) => ("ok", m),
        Err(e) => ("err", e),
    };
    Reply::Redirect(format!("{path}{sep}{k}={}{anchor}", url_encode(&m)), None)
}

fn f<'a>(form: &'a HashMap<String, String>, k: &str) -> &'a str {
    form.get(k).map(|s| s.as_str()).unwrap_or("")
}

fn opt(form: &HashMap<String, String>, k: &str) -> Option<String> {
    let v = f(form, k).trim();
    (!v.is_empty()).then(|| v.to_string())
}

// ---------------------------------------------------------------- routes

fn route(
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    form: &HashMap<String, String>,
    token: Option<String>,
    client: Option<IpAddr>,
) -> Reply {
    match (method, path) {
        ("GET", "/static/app.css") => return Reply::Asset("text/css; charset=utf-8", CSS),
        ("GET", "/static/app.js") => return Reply::Asset("text/javascript; charset=utf-8", JS),
        ("GET", "/static/chat.js") => {
            return Reply::Asset("text/javascript; charset=utf-8", CHAT_JS)
        }
        ("GET", "/static/chat-licenses.txt") => return Reply::Text(CHAT_LICENSES.into()),
        ("GET", "/static/logo.svg") => return Reply::Asset("image/svg+xml", LOGO_FILE),
        ("GET", "/login") => {
            return login_page(query.get("err").map(|s| s.as_str()), f(query, "next"))
        }
        ("POST", "/login") => return login_post(form, client),
        ("POST", "/login/passkey") => return passkey_login_post(form, client),
        ("POST", "/passkey/begin") if f(form, "purpose") == "login" => {
            return passkey_begin(None, client, "login")
        }
        _ => {}
    }

    // Everything else needs a session.
    let mut c = Ctx {
        token,
        client,
        csrf: String::new(),
        user: String::new(),
        path: path.to_string(),
        passkey: false,
        session: String::new(),
        chat: false,
        admin: false,
        lang: crate::i18n::AUTO.into(),
    };
    let login = || login_url(&page_of(method, path, query), None);
    if c.token.is_none() {
        return Reply::Redirect(login(), None);
    }
    let who = match call(&c, Op::Whoami) {
        Ok(r) => r,
        // The API restarts (an update): the session is as good as before.
        Err(_) => return no_api_page(&c, method),
    };
    match who.ok.then_some(who.data) {
        Some(v) => {
            c.user = v["user"].as_str().unwrap_or("").to_string();
            c.csrf = v["csrf"].as_str().unwrap_or("").to_string();
            c.passkey = v["passkey"].as_bool().unwrap_or(false);
            c.session = v["session"].as_str().unwrap_or("").to_string();
            c.chat = v["chat"].as_bool().unwrap_or(false);
            c.admin = v["admin"].as_bool().unwrap_or(false);
            c.lang = v["lang"].as_str().unwrap_or(crate::i18n::AUTO).to_string();
            if let Some(l) = v["lang_default"].as_str() {
                set_hub_lang(l);
            }
            use_lang(Some(&c.lang));
        }
        None => return Reply::Redirect(login(), Some(clear_cookie())),
    }
    if method == "POST" && !crate::webauth::same(f(form, "csrf"), &c.csrf) {
        return back(
            "/",
            Err(t("stale form; reload the page and try again").into()),
        );
    }
    let flash = Flash {
        ok: query.get("ok").cloned(),
        err: query.get("err").cloned(),
    };
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    let name = seg.get(1).and_then(|s| url_decode(s)).unwrap_or_default();

    match (method, seg.as_slice()) {
        ("GET", [""]) => map_page(&c, &flash),
        ("GET", ["map.svg"]) => match get::<Overview>(&c, Op::Overview) {
            Ok(o) => Reply::Svg(map::svg(&o)),
            Err(e) => Reply::Text(e),
        },
        ("POST", ["logout"]) => {
            let _ = call(&c, Op::Logout);
            Reply::Redirect("/login".into(), Some(clear_cookie()))
        }

        ("GET", ["approvals"]) => approvals_page(&c, &flash),
        ("POST", ["approvals", id, action @ ("approve" | "deny")]) => {
            let back_to = match form.get("back") {
                Some(b) if b.starts_with("/space/") => b.clone(),
                _ => "/approvals".to_string(),
            };
            let r = get::<crate::asks::Ask>(
                &c,
                Op::AskDecide {
                    id: id.to_string(),
                    approve: *action == "approve",
                    reason: f(form, "reason").into(),
                },
            );
            back(
                &back_to,
                r.map(|a| {
                    if a.state == "approved" {
                        trt!("approved; it runs now on {host}: {cmd}", host = a.host, cmd = a.cmd)
                    } else {
                        trt!("refused on {host}: {cmd}", host = a.host, cmd = a.cmd)
                    }
                }),
            )
        }
        ("GET", ["spaces"]) => spaces_page(&c, &flash),
        ("POST", ["spaces"]) => {
            // Ticked agents (agent-claude=on), in the form's order; a
            // single <select name=agent> works too.
            let agents = {
                let o = get::<Overview>(&c, Op::Overview)
                    .map(|o| o.agents)
                    .unwrap_or_default();
                let mut v: Vec<String> = o
                    .into_iter()
                    .filter(|a| f(form, &format!("agent-{a}")) == "on")
                    .collect();
                v.extend(opt(form, "agent"));
                v
            };
            // The form names a space by hand (the command line may leave
            // it to blackthorn).
            if f(form, "name").trim().is_empty() {
                return back(
                    "/spaces",
                    Err(trt!("give the space a name ({rules})", rules = t(NAME_RULES))),
                );
            }
            let space = NewSpace {
                host: f(form, "host").into(),
                agent_args: agents
                    .iter()
                    .map(|a| {
                        (
                            a.clone(),
                            f(form, &format!("args-{a}"))
                                .split_whitespace()
                                .map(String::from)
                                .collect::<Vec<_>>(),
                        )
                    })
                    .filter(|(_, v)| !v.is_empty())
                    .collect(),
                agents,
                name: opt(form, "name").map(|n| n.trim().to_string()),
                single: f(form, "single") == "on",
                local: f(form, "local") == "on",
                rc_name: opt(form, "rc_name"),
                args: f(form, "args")
                    .split_whitespace()
                    .map(String::from)
                    .collect(),
                access: match f(form, "login") {
                    "root" => Some(parse_usual(f(form, "then"))),
                    "ask" => Some(crate::state::Access::User),
                    "" => None,
                    other => Some(parse_usual(other)),
                },
                root: match f(form, "login") {
                    "root" => Some(root_value(form)),
                    "ask" => Some("ask".into()),
                    "" => None,
                    _ => Some("no".into()),
                },
                owner: None,
            };
            match get::<ops::NewDone>(&c, Op::SpaceNew {
                    space,
                    code: f(form, "code").into(),
                },
            ) {
                Ok(d) => {
                    let mut m = trt!("created {name}", name = d.name);
                    for n in &d.notes {
                        m.push_str(&format!("; {n}"));
                    }
                    back(&format!("/space/{}", url_encode(&d.name)), Ok(m))
                }
                Err(e) => back("/spaces", Err(e)),
            }
        }
        ("GET", ["space", _]) => space_page(&c, &name, query.contains_key("archived"), &flash),
        ("GET", ["space", _, "screen"]) => {
            match get::<String>(
                &c,
                Op::SpaceScreen {
                    name: name.clone(),
                    agent: query.get("agent").cloned(),
                },
            ) {
                Ok(s) => Reply::Text(s),
                Err(e) => Reply::Text(format!("({e})")),
            }
        }
        ("POST", ["space", _, action]) => space_post(&c, &name, action, form),
        ("GET", ["space", _, "chat", id]) => chat_page(&c, &name, id, &flash),
        ("GET", ["space", _, "chat", id, "feed"]) => chat_feed(&c, &name, id, query),
        ("GET", ["space", _, "chat", id, "export"]) => chat_export(&c, &name, id, None, query),
        ("POST", ["space", _, "chat", id, action]) => chat_post(&c, &name, id, action, form),
        ("GET", ["space", _, "picture", agent, file]) => chat_picture(&c, &name, agent, file),
        // A chat of an agent behind a bridge: /space/NAME/antigravity/ID.
        ("GET", ["space", _, agent, id, "export"]) if agent_ok(agent) => {
            chat_export(&c, &name, id, Some(agent), query)
        }
        ("GET", ["space", _, agent, id]) if agent_ok(agent) => {
            codex_page(&c, &name, agent, id, query, &flash)
        }
        ("GET", ["space", _, agent, id, "feed"]) if agent_ok(agent) => {
            codex_feed(&c, &name, agent, id, query)
        }
        ("POST", ["space", _, agent, id, action]) if agent_ok(agent) => {
            codex_post(&c, &name, agent, id, action, form)
        }

        ("GET", ["hosts"]) => hosts_page(&c, &flash),
        ("POST", ["hosts", "scan"]) => host_scan(&c, form),
        ("POST", ["hosts"]) => {
            let keys: Vec<String> = serde_json::from_str(f(form, "keys")).unwrap_or_default();
            let n = f(form, "name").to_string();
            match get::<String>(
                &c,
                Op::HostAdd {
                    name: n.clone(),
                    target: f(form, "target").into(),
                    port: f(form, "port").parse().unwrap_or(22),
                    keys,
                    code: f(form, "code").into(),
                },
            ) {
                Ok(_) => back(
                    &format!("/host/{}", url_encode(&n)),
                    Ok(trt!(
                        "added {name}; install the key line below on it, then press Check",
                        name = n
                    )),
                ),
                Err(e) => back("/hosts", Err(e)),
            }
        }
        ("GET", ["host", _]) => host_page(&c, &name, &flash),
        ("POST", ["host", _, action]) => host_post(&c, &name, action, form),

        ("GET", ["settings"]) => settings_page(&c, &flash),
        ("POST", ["settings"]) => settings_post(&c, form),
        ("POST", ["update"]) => match get::<String>(
            &c,
            Op::Update {
                code: f(form, "code").into(),
            },
        ) {
            Ok(tag) => updating_page(&c, &tag),
            Err(e) => back("/settings#update", Err(e)),
        },
        ("POST", ["ca", "recovery"]) => match get::<String>(
            &c,
            Op::CaRecovery {
                replace: f(form, "replace") == "1",
                code: f(form, "code").into(),
            },
        ) {
            Ok(key) => Reply::Html(
                200,
                page(
                    &c,
                    t("Recovery key"),
                    &format!(
                        "<h1>{}</h1><section class=\"card\"><p>{}</p>\
                         <pre class=\"secret\">{}</pre><p class=\"hint\">{}</p><p><a href=\"/settings#ca\">{}</a></p></section>",
                        t("The recovery key"),
                        t("Save it now, away from this hub: in a password manager, or on paper. \
                           <b>It is shown only this once</b> and not kept here."),
                        esc(&key),
                        t("After a break-in: on a new hub, <code>sudo thorn ca rotate --recovery-key FILE</code> \
                           makes a new hub CA and gets every machine to trust it instead of the old one."),
                        t("Done"),
                    ),
                    &Flash::default(),
                ),
            ),
            Err(e) => back("/settings#ca", Err(e)),
        },
        ("POST", ["claude", "install"]) => back(
            "/settings#claude",
            get::<serde_json::Value>(
                &c,
                Op::ClaudeInstall {
                    code: f(form, "code").into(),
                },
            )
            .map(|_| t("installing Claude Code; this takes a minute").into()),
        ),
        ("POST", ["antigravity", "install"]) => back(
            "/settings#antigravity",
            get::<serde_json::Value>(
                &c,
                Op::AntigravityInstall {
                    code: f(form, "code").into(),
                },
            )
            .map(|_| t("installing Antigravity; this takes a minute or two").into()),
        ),
        ("POST", ["codex", "install"]) => back(
            "/settings#codex",
            get::<serde_json::Value>(
                &c,
                Op::CodexInstall {
                    code: f(form, "code").into(),
                },
            )
            .map(|_| t("installing Codex; this takes a minute").into()),
        ),
        ("POST", ["tailscale", action]) => {
            let code = f(form, "code").to_string();
            let op = match *action {
                "install" => Op::TailscaleInstall { code },
                "up" => Op::TailscaleUp { code },
                "web-on" => Op::TailscaleWeb { on: true, code },
                "web-off" => Op::TailscaleWeb { on: false, code },
                _ => return back("/settings#tailscale", Err(t("unknown action").into())),
            };
            back("/settings#tailscale", get::<String>(&c, op))
        }
        ("POST", ["update", "check"]) => {
            let r = get::<ops::UpdateInfo>(&c, Op::UpdateCheck { refresh: true });
            back(
                "/settings#update",
                r.map(|u| match (u.error, u.newer, u.latest) {
                    (Some(e), _, _) => trt!("could not check: {error}", error = e),
                    (None, true, Some(tag)) => trt!("{tag} is available", tag = tag),
                    _ => t("this is the latest release").into(),
                }),
            )
        }

        ("POST", ["notify"]) => {
            let token = form
                .get("token")
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty());
            let token = if f(form, "clear_token") == "on" {
                Some(String::new())
            } else {
                token
            };
            back(
                "/settings#notify",
                get::<NotifyView>(
                    &c,
                    Op::NotifySet {
                        url: f(form, "url").into(),
                        token,
                        code: f(form, "code").into(),
                    },
                )
                .map(|v| {
                    if v.url.is_empty() {
                        t("notifications off").into()
                    } else {
                        t("saved; press Send a test to check").into()
                    }
                }),
            )
        }
        ("POST", ["notify", "test"]) => back(
            "/settings#notify",
            get::<serde_json::Value>(&c, Op::NotifyTest)
                .map(|_| t("test sent; it should be on your phone").into()),
        ),

        ("POST", ["passkey", "begin"]) => passkey_begin(Some(&c), client, f(form, "purpose")),

        ("GET", ["account"]) => account_page(&c, &flash),
        ("POST", ["account", action]) => account_post(&c, action, form),

        ("GET", ["bridges"]) => Reply::Redirect("/spaces".into(), None),
        ("GET", ["chats"]) => chats_page(&c, &flash),
        ("POST", ["chats"]) => {
            let space = f(form, "space").to_string();
            if space.is_empty() {
                back("/chats", Err(t("choose a space").into()))
            } else if matches!(f(form, "agent"), "" | crate::config::CLAUDE) {
                space_post(&c, &space, "chat-new", form)
            } else {
                space_post(&c, &space, "codex-new", form)
            }
        }
        _ => Reply::Html(
            404,
            page(
                &c,
                t("Not found"),
                &format!("<h1>{}</h1>", t("Not found")),
                &Flash::default(),
            ),
        ),
    }
}

/// An agent's name as it may stand in a path.
fn agent_ok(agent: &str) -> bool {
    (1..=32).contains(&agent.len())
        && agent
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// A picture sent with a message.
fn chat_picture(c: &Ctx, name: &str, agent: &str, file: &str) -> Reply {
    let file = url_decode(file).unwrap_or_default();
    let kind = crate::codex::picture_type(&file);
    let data = get::<String>(
        c,
        Op::ChatPicture {
            name: name.into(),
            agent: agent.into(),
            file,
        },
    )
    .ok()
    .and_then(|d| {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode(d).ok()
    });
    match data {
        Some(d) => Reply::Picture(kind, d),
        None => not_found(c, &Flash::default()),
    }
}

/// The files sent with a message: pictures shown, small, each a link to
/// itself; others by name. `n`: the space, as in a path.
fn sent_files_html(n: &str, agent: &str, files: &[String]) -> String {
    let all: String = files
        .iter()
        .map(|f| {
            let name = esc(crate::codex::shown_name(f));
            match crate::codex::picture_of(f) {
                Some(p) => format!(
                    "<a class=\"sent-pic\" href=\"/space/{n}/picture/{a}/{p}\" target=\"_blank\" rel=\"noopener\" \
                     title=\"{name}\"><img src=\"/space/{n}/picture/{a}/{p}\" alt=\"{name}\"></a>",
                    a = url_encode(agent),
                    p = url_encode(p),
                ),
                None => format!(
                    "<span class=\"sent-file\">{}{name}</span>",
                    if crate::codex::is_picture(f) || f == "picture" {
                        "🖼 "
                    } else {
                        "📎 "
                    },
                ),
            }
        })
        .collect();
    if all.is_empty() {
        return all;
    }
    format!("<div class=\"sent-files\">{all}</div>")
}

fn clear_cookie() -> String {
    format!("{COOKIE}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")
}

#[derive(Default)]
struct Flash {
    ok: Option<String>,
    err: Option<String>,
}

// ---------------------------------------------------------------- pages

const MENU: &[(&str, &str)] = &[
    ("/", nt("Map")),
    ("/hosts", nt("Machines")),
    ("/spaces", nt("Spaces")),
    ("/chats", nt("Chats")),
];

/// Which menu entry a page belongs to.
fn section(path: &str) -> &'static str {
    match path.trim_start_matches('/').split('/').next().unwrap_or("") {
        "spaces" | "space" => "/spaces",
        "chats" => "/chats",
        "hosts" | "host" => "/hosts",
        "settings" | "update" => "/settings",
        "account" => "/account",
        "approvals" => "/approvals",
        _ => "/",
    }
}

fn page(c: &Ctx, title: &str, body: &str, flash: &Flash) -> String {
    page_with(c, title, body, flash, "")
}

/// `head`: extra tags for <head>, e.g. a refresh while an update runs.
fn page_with(c: &Ctx, title: &str, body: &str, flash: &Flash, head: &str) -> String {
    let mut fl = String::new();
    if let Some(m) = &flash.ok {
        fl.push_str(&format!("<p class=\"flash ok\">{}</p>", esc(m)));
    }
    if let Some(m) = &flash.err {
        fl.push_str(&format!("<pre class=\"flash err\">{}</pre>", esc(m)));
    }
    let nav = if c.user.is_empty() {
        String::new()
    } else {
        let here = section(&c.path);
        let links: String = MENU
            .iter()
            .filter(|(href, _)| c.admin || matches!(*href, "/" | "/spaces" | "/chats"))
            .map(|(href, label)| {
                format!(
                    "<a href=\"{href}\"{}>{}</a>",
                    if *href == here {
                        " class=\"on\" aria-current=\"page\""
                    } else {
                        ""
                    },
                    t(label)
                )
            })
            .collect();
        // Root commands waiting for this account.
        let waiting = get::<Vec<crate::asks::Ask>>(c, Op::AskList { all: false })
            .map(|v| v.len())
            .unwrap_or(0);
        let links = format!(
            "{links}<a href=\"/approvals\"{}>{}{}</a>",
            if here == "/approvals" {
                " class=\"on\" aria-current=\"page\""
            } else {
                ""
            },
            t("Approvals"),
            if waiting > 0 {
                format!(" <span class=\"count\">{waiting}</span>")
            } else {
                String::new()
            }
        );
        format!(
            "<nav class=\"menu\">{links}</nav><div class=\"me\">{}<a href=\"/account\"{}>{}</a>\
             <form method=\"post\" action=\"/logout\" class=\"inline\">{}<button class=\"link\">{}</button></form></div>",
            if c.admin {
                format!(
                    "<a href=\"/settings\"{}>{}</a>",
                    if here == "/settings" {
                        " class=\"on\" aria-current=\"page\""
                    } else {
                        ""
                    },
                    t("Settings")
                )
            } else {
                String::new()
            },
            if here == "/account" { " class=\"on\"" } else { "" },
            esc(&c.user),
            csrf(c),
            t("Log out")
        )
    };
    let lang = crate::i18n::current();
    // The script's messages in this language (app.js reads them).
    let messages = if lang == "en" {
        String::new()
    } else {
        format!(
            "<script type=\"application/json\" id=\"bt-i18n\">{}</script>",
            crate::i18n::js_messages()
        )
    };
    let (css, js, logo) = stamps();
    format!(
        "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{} · blackthorn</title><link rel=\"stylesheet\" href=\"/static/app.css?v={css}\">\
         <link rel=\"icon\" href=\"/static/logo.svg?v={logo}\" type=\"image/svg+xml\">{head}{messages}\
         <script src=\"/static/app.js?v={js}\" defer></script></head><body{}>\
         <header class=\"top\"><div class=\"bar\"><a class=\"brand\" href=\"/\">{LOGO}blackthorn</a>\
         <span class=\"version\" title=\"{}\">v{VERSION}</span></div>{nav}</header>\
         <main>{fl}{body}</main></body></html>",
        esc(title),
        if c.passkey { " data-passkey=\"1\"" } else { "" },
        t("blackthorn version"),
    )
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The logo inline (colored by the stylesheet), and as a file (favicon).
const LOGO: &str =
    "<svg class=\"logo\" viewBox=\"0 0 32 32\" width=\"22\" height=\"22\" aria-hidden=\"true\">\
    <path class=\"logo-branch\" d=\"M3.1 26.5 L5.5 28.9 L21.7 12.7 L28.8 3.2 L19.3 10.3 Z\"/>\
    <path class=\"logo-branch\" d=\"M13.4 21 L16.4 18 L23.4 21.4 Z\"/>\
    <path class=\"logo-branch\" d=\"M5 24.6 L7.4 22.2 L1.6 17.2 Z\"/>\
    <circle class=\"logo-berry\" cx=\"10.6\" cy=\"12.4\" r=\"6\"/></svg>";
const LOGO_FILE: &str = include_str!("../assets/logo.svg");

fn csrf(c: &Ctx) -> String {
    format!(
        "<input type=\"hidden\" name=\"csrf\" value=\"{}\">",
        esc(&c.csrf)
    )
}

fn code_field() -> String {
    format!(
        "<label>{} <input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" \
         pattern=\"[0-9]{{6}}\" maxlength=\"6\" required class=\"code\"></label>",
        t("Authenticator code")
    )
}

fn button(c: &Ctx, action: &str, label: &str, class: &str, extra: &str) -> String {
    format!(
        "<form method=\"post\" action=\"{}\" class=\"inline\">{}{extra}<button class=\"{class}\">{}</button></form>",
        esc(action),
        csrf(c),
        esc(label)
    )
}

/// A Rename button that pops up a small form asking for the new name and
/// a code. Plain HTML (an open <details> drawn as a dialog; clicking the
/// dimmed backdrop closes it), so it works without the script too.
/// `title` says what is renamed ("Rename machine"); `field` is the form
/// field the new name goes in; `hidden` adds fields; `note` (HTML) goes
/// under the name.
fn rename_dialog(
    c: &Ctx,
    action: &str,
    title: &str,
    field: &str,
    current: &str,
    hidden: &str,
    note: &str,
) -> String {
    format!(
        "<details class=\"pop\"><summary class=\"btn\">{}</summary>\
         <form method=\"post\" action=\"{}\" class=\"stack pop-body\" role=\"dialog\" aria-label=\"{}\">{}{hidden}\
         <h2>{}</h2><label>{} <input name=\"{field}\" value=\"{}\" required maxlength=\"100\" \
         autocomplete=\"off\" spellcheck=\"false\"></label>{note}{}\
         <div class=\"buttons\"><button class=\"primary\">{}</button>\
         <button type=\"button\" class=\"link\" data-close hidden>{}</button></div></form></details>",
        t("Rename"),
        esc(action),
        esc(title),
        csrf(c),
        esc(title),
        t("New name"),
        esc(current),
        code_field(),
        t("Save"),
        t("Cancel"),
    )
}

/// A button that pops up a small form (like `rename_dialog`): `fields` go
/// inside, with the CSRF value; `summary_class` styles the button.
fn pop_dialog(
    c: &Ctx,
    action: &str,
    label: &str,
    summary_class: &str,
    title: &str,
    fields: &str,
    submit: &str,
) -> String {
    format!(
        "<details class=\"pop\"><summary class=\"btn {summary_class}\">{}</summary>\
         <form method=\"post\" action=\"{}\" class=\"stack pop-body\" role=\"dialog\" aria-label=\"{}\">{}\
         <h2>{}</h2>{fields}<div class=\"buttons\"><button class=\"primary\">{}</button>\
         <button type=\"button\" class=\"link\" data-close hidden>{}</button></div></form></details>",
        esc(label),
        esc(action),
        esc(title),
        csrf(c),
        esc(title),
        esc(submit),
        t("Cancel"),
    )
}

/// The fields of a new chat, the same for every agent: its name, then its
/// first message. An agent behind the hub's bridge (Codex, Antigravity) starts
/// a chat with one; Claude's is optional, and offered only where this
/// browser may type into chats.
fn new_chat_fields(agent: &str, message: bool) -> String {
    let codex = agent != crate::config::CLAUDE;
    let who = crate::config::agent_title(agent);
    let mut out = format!(
        "<label>{} <input name=\"title\" maxlength=\"100\" autocomplete=\"off\" \
         placeholder=\"{}\"></label>",
        t("Name"),
        tr!("optional: {agent} names it otherwise", agent = who)
    );
    if message {
        out.push_str(&format!(
            "<label>{} <textarea name=\"text\" rows=\"3\"{}></textarea></label>",
            t("Message"),
            if codex {
                format!(
                    " required placeholder=\"{}\"",
                    tr!("What should {agent} do?", agent = who)
                )
            } else {
                format!(
                    " placeholder=\"{}\"",
                    t("optional: what Claude should do first")
                )
            }
        ));
    }
    out
}

/// Text with a Copy button (the button appears only with the script).
fn copyable(id: &str, text: &str) -> String {
    format!(
        "<div class=\"copyable\"><pre class=\"wrap\" id=\"{id}\">{}</pre>\
         <button type=\"button\" class=\"copy\" data-copy=\"{id}\" hidden>{}</button></div>",
        esc(text),
        t("Copy")
    )
}

fn ago(secs: u64) -> String {
    match secs {
        0..=59 => t("just now").into(),
        60..=3599 => trt!("{n} min ago", n = secs / 60),
        3600..=86_399 => trt!("{n} h ago", n = secs / 3600),
        _ => trt!("{n} days ago", n = secs / 86_400),
    }
}

/// Where to go after logging in: a page of this site as a path, without the
/// message it last showed. Anything else is the start page.
fn next_page(next: &str) -> String {
    let home = || "/".to_string();
    let plain = next.len() <= 2000 && next.chars().all(|c| c.is_ascii_graphic() && c != '\\');
    if !plain || !next.starts_with('/') || next.starts_with("//") {
        return home();
    }
    let (rest, anchor) = match next.split_once('#') {
        Some((r, a)) => (r, format!("#{a}")),
        None => (next, String::new()),
    };
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    if path == "/login" || path.starts_with("/login/") || path == "/logout" {
        return home();
    }
    let keep: Vec<&str> = query
        .split('&')
        .filter(|kv| !kv.is_empty() && !matches!(kv.split('=').next(), Some("ok" | "err")))
        .collect();
    if keep.is_empty() {
        format!("{path}{anchor}")
    } else {
        format!("{path}?{}{anchor}", keep.join("&"))
    }
}

/// The page a request without a session was for: itself, or for a form or
/// what a page's script reads, the page that is on.
fn page_of(method: &str, path: &str, query: &HashMap<String, String>) -> String {
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    match seg.as_slice() {
        ["space", n, agent, id, _] if *agent != "picture" => {
            return format!("/space/{n}/{agent}/{id}")
        }
        ["space", n, "screen"] => return format!("/space/{n}"),
        _ => {}
    }
    if method == "POST" {
        return match seg.as_slice() {
            ["space", n, ..] => format!("/space/{n}"),
            ["host", n, ..] => format!("/host/{n}"),
            [page @ ("approvals" | "spaces" | "hosts" | "settings" | "account" | "chats"), ..] => {
                format!("/{page}")
            }
            _ => "/".into(),
        };
    }
    let mut q: Vec<String> = query
        .iter()
        .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
        .collect();
    q.sort();
    if q.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", q.join("&"))
    }
}

/// The login page, which goes on to `next`.
fn login_url(next: &str, err: Option<&str>) -> String {
    let next = next_page(next);
    let mut q = Vec::new();
    if let Some(e) = err {
        q.push(format!("err={}", url_encode(e)));
    }
    if next != "/" {
        q.push(format!("next={}", url_encode(&next)));
    }
    if q.is_empty() {
        "/login".into()
    } else {
        format!("/login?{}", q.join("&"))
    }
}

/// The hub's API does not answer: the page tries again by itself.
fn no_api_page(c: &Ctx, method: &str) -> Reply {
    let again = if method == "GET" {
        "<meta http-equiv=\"refresh\" content=\"5\">"
    } else {
        ""
    };
    let body = format!(
        "{again}<section class=\"card narrow\"><h1>{}</h1><p>{}</p></section>",
        t("The hub is starting"),
        t("It does not answer yet, as after an update. You are still logged in; this page tries again \
           every few seconds."),
    );
    Reply::Html(
        503,
        page(c, t("The hub is starting"), &body, &Flash::default()),
    )
}

fn login_page(err: Option<&str>, next: &str) -> Reply {
    let next = match next_page(next) {
        n if n == "/" => String::new(),
        n => format!(
            "<input type=\"hidden\" name=\"next\" value=\"{}\">",
            esc(&n)
        ),
    };
    let c = Ctx {
        token: None,
        client: None,
        csrf: String::new(),
        user: String::new(),
        path: "/login".into(),
        passkey: false,
        session: String::new(),
        chat: false,
        admin: false,
        lang: crate::i18n::AUTO.into(),
    };
    let passkey = if https() {
        format!(
            "<div class=\"passkey-login\" hidden><button type=\"button\" class=\"primary\" data-passkey-login>{}</button>\
             <p class=\"hint\">{}</p></div>\
             <form method=\"post\" action=\"/login/passkey\" id=\"passkey-login\" hidden><input type=\"hidden\" name=\"answer\">{next}</form>",
            t("Log in with a passkey"),
            t("or with your password and authenticator code:")
        )
    } else {
        String::new()
    };
    let body = format!(
        "<section class=\"card narrow\"><h1>{}</h1>{passkey}\
         <form method=\"post\" action=\"/login\" class=\"stack\">{next}\
         <label>{} <input name=\"user\" autocomplete=\"username\" required autofocus></label>\
         <label>{} <input name=\"password\" type=\"password\" autocomplete=\"current-password\" required></label>\
         <label>{} <input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" required class=\"code\"></label>\
         <label class=\"check\"><input type=\"checkbox\" name=\"chat\" value=\"1\"> {}</label>\
         <button class=\"primary\">{}</button>\
         <p class=\"hint\">{}</p><p class=\"hint\">{}</p></form></section>",
        t("Log in"),
        t("Account"),
        t("Password"),
        t("Authenticator code"),
        t("Also type into chats from this browser (a code works once, so this saves a second one)"),
        t("Log in"),
        t("Lost your phone? A recovery code works in place of the authenticator code."),
        t("No account yet? On the hub, run <code>sudo thorn web user add &lt;name&gt;</code>."),
    );
    let flash = Flash {
        ok: None,
        err: err.map(String::from),
    };
    Reply::Html(200, page(&c, t("Log in"), &body, &flash))
}

/// A WebAuthn challenge for the page's script, as JSON.
fn passkey_begin(c: Option<&Ctx>, client: Option<IpAddr>, purpose: &str) -> Reply {
    let r = api::call(&request(
        c.and_then(|c| c.token.clone()),
        c.map(|c| c.csrf.clone()),
        client,
        Op::PasskeyBegin {
            purpose: purpose.into(),
        },
    ));
    match r {
        Ok(r) if r.ok => Reply::Json(200, r.data.to_string()),
        Ok(r) => Reply::Json(
            400,
            serde_json::json!({ "error": r.error.unwrap_or_default() }).to_string(),
        ),
        Err(e) => Reply::Json(
            500,
            serde_json::json!({ "error": format!("{e:#}") }).to_string(),
        ),
    }
}

fn passkey_login_post(form: &HashMap<String, String>, client: Option<IpAddr>) -> Reply {
    let answer = match serde_json::from_str(f(form, "answer")) {
        Ok(a) => a,
        Err(_) => {
            return Reply::Redirect(
                login_url(f(form, "next"), Some(t("no passkey answer"))),
                None,
            )
        }
    };
    let r = api::call(&request(None, None, client, Op::PasskeyLogin { answer }));
    login_reply(r, f(form, "next"))
}

fn login_post(form: &HashMap<String, String>, client: Option<IpAddr>) -> Reply {
    let r = api::call(&request(
        None,
        None,
        client,
        Op::Login {
            user: f(form, "user").into(),
            password: f(form, "password").into(),
            code: f(form, "code").into(),
            chat: f(form, "chat") == "1",
        },
    ));
    login_reply(r, f(form, "next"))
}

fn login_reply(r: Result<Response>, next: &str) -> Reply {
    match r {
        Ok(r) if r.ok => {
            let token = r.data["token"].as_str().unwrap_or("").to_string();
            let age = r.data["max_age"].as_u64().unwrap_or(24 * 3600);
            let mut cookies =
                format!("{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={age}");
            // Unlocked for chats at the same time (several cookies are
            // separated by a newline).
            if let Some(chat) = r.data["chat"]
                .as_str()
                .filter(|c| c.len() == 64 && c.chars().all(|c| c.is_ascii_hexdigit()))
            {
                cookies.push_str(&format!(
                    "\n{CHAT_COOKIE}={chat}; HttpOnly; SameSite=Strict; Path=/; Max-Age={age}"
                ));
            }
            Reply::Redirect(next_page(next), Some(cookies))
        }
        Ok(r) => Reply::Redirect(
            login_url(next, Some(r.error.as_deref().unwrap_or(t("failed")))),
            None,
        ),
        Err(e) => Reply::Redirect(login_url(next, Some(&format!("{e:#}"))), None),
    }
}

fn overview_or_error(c: &Ctx, title: &str, flash: &Flash) -> std::result::Result<Overview, Reply> {
    get::<Overview>(c, Op::Overview).map_err(|e| {
        Reply::Html(
            500,
            page(
                c,
                title,
                &format!("<pre class=\"flash err\">{}</pre>", esc(&e)),
                flash,
            ),
        )
    })
}

/// The hub's health: the checks that failed, or one line saying all passed.
fn health(o: &Overview) -> String {
    let hub = &o.hub;
    let mut bad: Vec<String> = Vec::new();
    if !hub.firewall_loaded {
        bad.push(t("the firewall is NOT loaded: run <code>sudo thorn apply</code>").into());
    }
    if hub.timer != "active" {
        bad.push(tr!(
            "the block timer is {state}: blocks and root time will not expire",
            state = hub.timer
        ));
    }
    let runs_claude = o
        .spaces
        .iter()
        .any(|s| s.agents.iter().any(|a| a.agent == crate::config::CLAUDE));
    if hub.claude_version.is_none() && runs_claude {
        bad.push(
            t("Claude Code is not installed: install it under <a href=\"/settings#claude\">Settings</a>").into(),
        );
    }
    if hub.admin_from.is_empty() {
        bad.push(
            t(
                "admin from anywhere: anything that reaches the hub may try to log in. \
               <a href=\"/settings#inbound.admin_from\">List your devices</a>",
            )
            .into(),
        );
    }
    for h in &o.hosts {
        if let Some(p) = &h.clock {
            bad.push(format!(
                "<a href=\"/host/{}\">{}</a>: {}",
                url_encode(&h.name),
                esc(&h.name),
                esc(p)
            ));
        }
    }
    if hub.clock_synced == Some(false) {
        bad.push(
            t(
                "its clock is not kept in time (NTP): authenticator codes may be refused. \
             See timedatectl; turn it on with timedatectl set-ntp true",
            )
            .to_string(),
        );
    }
    if hub.memory_available_mb.is_some_and(|m| m <= 300) {
        bad.push(tr!(
            "low memory: {mb} MB free",
            mb = hub.memory_available_mb.unwrap_or(0)
        ));
    }
    let facts = format!(
        "<dl class=\"facts\"><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>Claude Code</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd></dl>",
        t("Firewall"),
        if hub.firewall_loaded { t("on") } else { t("NOT LOADED") },
        t("Block timer"),
        esc(&hub.timer),
        esc(hub.claude_version.as_deref().unwrap_or(t("missing"))),
        t("Admin from"),
        if hub.admin_from.is_empty() {
            t("anywhere").to_string()
        } else {
            esc(&hub.admin_from.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", "))
        },
        t("Refused inbound"),
        tr!("{n} address(es)", n = hub.denied_inbound.len()),
        t("Memory free"),
        hub.memory_available_mb.map(|m| format!("{m} MB")).unwrap_or_else(|| "-".into()),
    );
    if bad.is_empty() {
        format!(
            "<details class=\"health ok\"><summary><span class=\"dot ok\"></span>{}</summary>{facts}</details>",
            t("All hub checks pass")
        )
    } else {
        format!(
            "<details class=\"health bad\" open><summary><span class=\"dot bad\"></span>{}</summary>\
             <ul>{}</ul>{facts}</details>",
            tr!("{n} hub check(s) need you", n = bad.len()),
            bad.iter().map(|b| format!("<li>{b}</li>")).collect::<String>()
        )
    }
}

fn map_page(c: &Ctx, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, t("Map"), flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let mut b = health(&o);

    let attention: Vec<String> = o
        .spaces
        .iter()
        .filter(|s| s.state != "running" && s.state != "stopped")
        .map(|s| {
            format!(
                "<li><a href=\"/space/{}\">{}</a>: {}</li>",
                url_encode(&s.name),
                esc(&s.name),
                esc(&state_word(&s.state))
            )
        })
        .chain(o.hosts.iter().filter(|h| h.blocked).map(|h| {
            format!(
                "<li><a href=\"/host/{}\">{}</a>: {}</li>",
                url_encode(&h.name),
                esc(&h.name),
                esc(&h.status)
            )
        }))
        .collect();
    if !attention.is_empty() {
        b.push_str(&format!(
            "<section class=\"card attention\"><h2>{}</h2><ul>{}</ul></section>",
            t("Needs attention"),
            attention.join("")
        ));
    }
    b.push_str(&format!(
        "<section class=\"card graph-card\"><div class=\"graph-tools\" hidden>\
         <button type=\"button\" data-map=\"in\" title=\"{}\">+</button>\
         <button type=\"button\" data-map=\"out\" title=\"{}\">−</button>\
         <button type=\"button\" data-map=\"fit\">{}</button>\
         <button type=\"button\" data-map=\"reset\" title=\"{}\">{}</button>\
         <span class=\"hint\">{}</span></div>\
         <div class=\"graph-wrap\" id=\"map\" data-refresh=\"/map.svg\">{}</div>\
         <p class=\"legend\"><span class=\"dot ok\"></span>{} <span class=\"dot warn\"></span>{} \
         <span class=\"dot idle\"></span>{} <span class=\"dot bad\"></span>{} \
         <span class=\"swatch ro\"></span>{} <span class=\"swatch user\"></span>{} \
         <span class=\"swatch admin\"></span>root \
         <span class=\"swatch cut\"></span>{} \
         <span class=\"swatch uses\"></span>{} \
         <span>{}</span></p></section>",
        t("Zoom in"),
        t("Zoom out"),
        t("Fit"),
        t("Put every box back where it started"),
        t("Reset layout"),
        t("Drag boxes to arrange them; drag the background to pan."),
        map::svg(&o),
        t("running"),
        // One colour for both: each waits for a person.
        format_args!("{} / {}", t("needs login"), t("waiting for you")),
        t("stopped"),
        t("failed"),
        t("read-only login"),
        t("user login"),
        t("blocked (a machine you cut off)"),
        t("a service it uses"),
        t("Arrows point the way commands go: from you, through the Claude app or the hub, to a space, to its \
           machine. Every connection is opened from the left end except Claude's Remote Control, which the space \
           keeps open out to the Claude app; machines never connect back to the hub. Frames are a company's cloud, \
           this hub, and your networks."),
    ));
    Reply::Html(200, page(c, t("Map"), &b, flash))
}

/// Where the space is reached from: the Claude app (Claude's Remote
/// Control), the Codex app (Codex's), the hub's chats, or only a terminal.
fn reach_badge(s: &SpaceView) -> String {
    let mut b = Vec::new();
    if s.has(crate::config::CLAUDE) {
        b.push(if s.remote_control {
            format!(
                "<span class=\"badge\" title=\"{}\">{}</span>",
                t("Claude's Remote Control is on"),
                t("Claude app")
            )
        } else {
            format!("<span class=\"badge local\">{}</span>", t("local only"))
        });
    }
    if s.codex_remote {
        b.push(format!(
            "<span class=\"badge\" title=\"{}\">{}</span>",
            t("Codex's Remote Control is on"),
            t("Codex app")
        ));
    }
    // (Codex with its app on has that badge.)
    let by_app =
        |a: &String| s.codex_remote && s.agent(a).is_some_and(|v| v.remote == Some(Remote::Codex));
    if s.bridged.iter().any(|a| !by_app(a)) {
        b.push(format!(
            "<span class=\"badge\">{}</span>",
            t("chats on the hub")
        ));
    }
    if b.is_empty() {
        b.push(format!("<span class=\"badge\">{}</span>", t("terminal")));
    }
    b.join(" ")
}

/// What an account may do with a space it does not own, as a badge.
fn level_text(l: crate::state::Level) -> &'static str {
    use crate::state::Level;
    match l {
        Level::View => t("you may view"),
        Level::Use => t("you may use"),
        Level::Manage => t("you may manage"),
        Level::Owner => t("owner"),
    }
}

/// A size in KB as people read it: "7 KB", "1.7 MB", "474 MB", "1.2 GB".
fn size_word(kb: u64) -> String {
    match kb {
        0..=1023 => format!("{kb} KB"),
        1024..=10_239 => format!("{:.1} MB", kb as f64 / 1024.0),
        10_240..=1_048_575 => format!("{} MB", kb / 1024),
        _ => format!("{:.1} GB", kb as f64 / 1_048_576.0),
    }
}

/// A space's or agent's state ("running", "needs login"…) in the page's
/// language; one it does not know stays as it is.
fn state_word(s: &str) -> String {
    match s {
        "running" => t("running"),
        "stopped" => t("stopped"),
        "failed" => t("failed"),
        "needs login" => t("needs login"),
        "waiting for you" => t("waiting for you"),
        "unsupported" => t("no longer supported"),
        "activating" => t("starting"),
        "deactivating" => t("stopping"),
        "no agent" => t("no agent"),
        other => return other.to_string(),
    }
    .to_string()
}

/// "claude · codex", with how each stands where it is not running.
fn agents_meta(s: &SpaceView) -> String {
    s.agents
        .iter()
        .map(|a| {
            let label = esc(&crate::space_cmd::agent_label(&a.agent, s.mode));
            if a.state == "running" || s.agents.len() == 1 {
                label
            } else {
                format!("{label} ({})", esc(&state_word(&a.state)))
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn space_controls(c: &Ctx, s: &SpaceView) -> String {
    let n = url_encode(&s.name);
    let revoke = if s.rooted() {
        format!(
            "<form method=\"post\" action=\"/space/{n}/root-off\" class=\"inline\" data-confirm=\"{}\">{}\
             <input type=\"hidden\" name=\"host\" value=\"*\"><button>{}</button></form>",
            tr!("Take root back from {space}? What it runs as root now is cut off.", space = s.name),
            csrf(c),
            t("Take root back")
        )
    } else {
        String::new()
    };
    if s.state == "needs login" {
        return format!(
            "<a class=\"btn primary\" href=\"/space/{n}#login\">{}</a>{revoke}",
            t("Sign in")
        );
    }
    // "failed" and "waiting for you" are also said of an agent whose unit
    // runs: starting it again is a restart.
    if matches!(s.state.as_str(), "running" | "failed" | "waiting for you") {
        format!(
            "{}{}{revoke}",
            button(c, &format!("/space/{n}/restart"), t("Restart"), "", ""),
            button(c, &format!("/space/{n}/stop"), t("Stop"), "", "")
        )
    } else {
        format!(
            "{}{revoke}",
            button(c, &format!("/space/{n}/start"), t("Start"), "primary", "")
        )
    }
}

/// How far a space goes on one of its machines now, as a badge:
/// read-only, user, root (with the time it has left).
fn machine_badge(m: &MachineView) -> String {
    use crate::state::Tier;
    match (m.tier, m.root.as_ref().and_then(|r| r.until)) {
        (Tier::ReadOnly, _) => format!("<span class=\"badge ro\">{}</span>", t("read-only")),
        (Tier::User, _) if m.root.as_ref().is_some_and(|r| r.ask) => {
            format!(
                "<span class=\"badge user\">{}</span>",
                t("user · root on approval")
            )
        }
        (Tier::User, _) => format!("<span class=\"badge user\">{}</span>", t("user")),
        (Tier::Root, Some(u)) => format!(
            "<span class=\"badge admin\">{}</span>",
            tr!(
                "root · {time} left",
                time = crate::ops::describe_left(u, crate::state::now())
            )
        ),
        (Tier::Root, None) => "<span class=\"badge admin\">root</span>".into(),
    }
}

/// "read-only" or "user" from a form.
fn parse_usual(v: &str) -> crate::state::Access {
    if v == "user" {
        crate::state::Access::User
    } else {
        crate::state::Access::Readonly
    }
}

/// The root time a form asks for: a preset, a number of hours, forever.
fn root_value(form: &HashMap<String, String>) -> String {
    match f(form, "root_for") {
        "custom" => format!("{}h", f(form, "root_hours").trim()),
        v => v.to_string(),
    }
}

/// For how long root is given: presets, a number of hours, or forever.
fn root_select(default: &str, ask: bool) -> String {
    let o: String = [
        "15m", "30m", "1h", "2h", "4h", "8h", "12h", "16h", "20h", "24h",
    ]
    .iter()
    .map(|d| {
        format!(
            "<option{}>{d}</option>",
            if *d == default { " selected" } else { "" }
        )
    })
    .collect();
    let ask = if ask {
        format!(
            "<option value=\"ask\">{}</option>",
            t("on approval: each command waits for you")
        )
    } else {
        String::new()
    };
    format!(
        "<label>{} <select name=\"root_for\">{o}<option value=\"custom\">{}</option>\
         <option value=\"forever\">{}</option>{ask}</select></label>\
         <label class=\"root-hours\">{} <input name=\"root_hours\" type=\"number\" min=\"1\" max=\"72\" \
         step=\"1\" placeholder=\"36\"></label>",
        t("For"),
        t("custom…"),
        t("until taken back"),
        t("Custom: hours (1–72)"),
    )
}

/// A link symbol before a machine's name: green when the space reaches
/// it now, grey when not, with why in its title.
fn link_icon(s: &MachineView) -> String {
    let (class, word) = if s.linked {
        ("ok", t("connected"))
    } else {
        ("off", t("not connected"))
    };
    format!(
        "<span class=\"reach-link {class}\" role=\"img\" aria-label=\"{word}: {why}\" title=\"{word}: {why}\">\
         <svg viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71\"/>\
         <path d=\"M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71\"/></svg></span>",
        why = esc(&s.link)
    )
}

/// Each machine of a space: the link symbol, its name, how far it goes.
fn machines_line(s: &SpaceView) -> String {
    s.machines
        .iter()
        .map(|m| {
            format!(
                "<li>{}<a href=\"/host/{}\">{}</a> {}</li>",
                link_icon(m),
                url_encode(&m.host),
                esc(&m.host),
                machine_badge(m)
            )
        })
        .collect()
}

fn space_card(c: &Ctx, s: &SpaceView) -> String {
    let chats = s
        .agent(crate::config::CLAUDE)
        .and_then(|a| a.chats_24h)
        .map(|n| format!(" · {}", tr!("{n} Claude chat(s) today", n = n)))
        .unwrap_or_default();
    format!(
        "<article class=\"item\"><div class=\"item-head\"><span class=\"dot {}\"></span>\
         <a class=\"item-name\" href=\"/space/{}\">{}</a>{}</div>\
         <ul class=\"on-machines\">{}</ul>\
         <p class=\"item-meta\">{} · {}{chats}</p><div class=\"buttons\">{}</div></article>",
        map::state_class(&s.state),
        url_encode(&s.name),
        esc(&s.name),
        reach_badge(s),
        machines_line(s),
        agents_meta(s),
        esc(&state_word(&s.state)),
        space_controls(c, s)
    )
}

/// A space's agents: how each stands, start or stop each, take one
/// away, add another.
fn agents_card(c: &Ctx, s: &SpaceView, available: &[String]) -> String {
    let n = url_encode(&s.name);
    let several = s.agents.len() > 1;
    let rows: String = s
        .agents
        .iter()
        .map(|a| {
            let hidden = format!("<input type=\"hidden\" name=\"agent\" value=\"{}\">", esc(&a.agent));
            let control = match a.state.as_str() {
                "needs login" => format!(
                    "<a class=\"btn\" href=\"/space/{n}#login\">{}</a>",
                    t("Sign in")
                ),
                "running" | "failed" | "waiting for you" => format!(
                    "{}{}",
                    button(c, &format!("/space/{n}/restart"), t("Restart"), "", &hidden),
                    button(c, &format!("/space/{n}/stop"), t("Stop"), "", &hidden)
                ),
                _ => button(c, &format!("/space/{n}/start"), t("Start"), "primary", &hidden),
            };
            let remove = if several {
                pop_dialog(
                    c,
                    &format!("/space/{n}/agent-rm"),
                    t("Remove"),
                    "danger",
                    &trt!("Remove {agent} from {space}", agent = a.agent, space = s.name),
                    &format!(
                        "{hidden}<p>{}</p><label class=\"check\"><input type=\"checkbox\" \
                         name=\"purge\"> {}</label>{}",
                        tr!(
                            "{agent} stops and its user here goes. Its sign-in and chats are archived on \
                             the hub unless you delete them.",
                            agent = a.agent
                        ),
                        t("Also delete its files"),
                        code_field()
                    ),
                    t("Remove"),
                )
            } else {
                String::new()
            };
            format!(
                "<li><span class=\"dot {}\"></span><b>{}</b> <span class=\"hint\">{}{}{}</span>\
                 <div class=\"buttons\">{control}{remove}</div></li>",
                map::state_class(&a.state),
                esc(&crate::space_cmd::agent_label(&a.agent, s.mode)),
                esc(&state_word(&a.state)),
                a.memory_mb.map(|m| format!(" · {m} MB")).unwrap_or_default(),
                if a.stale {
                    format!(
                        " · {}",
                        t("still on the version before the update: restart it to use the new one")
                    )
                } else {
                    String::new()
                },
            )
        })
        .collect();
    let more: Vec<&String> = available.iter().filter(|a| !s.has(a)).collect();
    let add =
        if more.is_empty() {
            String::new()
        } else {
            format!(
            "<form method=\"post\" action=\"/space/{n}/agent-add\" class=\"stack\">{}\
             <div class=\"fields\"><label>{} <select name=\"add\">{}</select></label>{}</div>\
             <p class=\"hint\">{}</p><div><button>{}</button></div></form>",
            csrf(c),
            t("Add"),
            more.iter()
                .map(|a| format!("<option>{}</option>", esc(a)))
                .collect::<String>(),
            code_field(),
            t("It runs as a user of its own here (it cannot read the others' sign-in or chats), \
               and may do on the space's machines what the space may."),
            t("Add agent"),
        )
        };
    format!(
        "<section class=\"card\" id=\"agents\"><h2>{}</h2><ul class=\"agents\">{rows}</ul>{add}</section>",
        t("Agents")
    )
}

/// A machine as an <option>, with what it offers its spaces (for the
/// forms' script: see `offers` in app.js).
fn host_option(h: &HostView, selected: bool) -> String {
    format!(
        "<option value=\"{n}\" data-tiers=\"{}\" data-ask=\"{}\" data-limits=\"{}\"{}>{n}</option>",
        h.tiers
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(" "),
        if h.ask { "1" } else { "" },
        esc(h.limits.as_deref().unwrap_or("")),
        if selected { " selected" } else { "" },
        n = esc(&h.name),
    )
}

/// Whether a machine offers a login choice of the forms ("root", "ask",
/// "user", "read-only").
fn offers(h: &HostView, want: &str) -> bool {
    match want {
        "ask" => h.ask,
        t => h.tiers.iter().any(|x| x.to_string() == t),
    }
}

/// The rules of a space's name, for the form (state::validate_name).
const NAME_PATTERN: &str = "[a-z][a-z0-9\\-]{0,31}";
const NAME_RULES: &str =
    nt("1–32 characters: lowercase letters, digits and '-', starting with a letter");

fn new_space_form(c: &Ctx, o: &Overview) -> String {
    let first = o.hosts.first();
    let hosts: String = o
        .hosts
        .iter()
        .enumerate()
        .map(|(i, h)| host_option(h, i == 0))
        .collect();
    let agents: String = o
        .agents
        .iter()
        .map(|a| {
            format!(
                "<label class=\"check\"><input type=\"checkbox\" name=\"agent-{0}\"{1}> {0}</label>",
                esc(a),
                if a == crate::config::CLAUDE { " checked" } else { "" }
            )
        })
        .collect();
    // The login choices; those the first machine does not offer start
    // hidden (the script shows them as the machine changes).
    let mut checked = false;
    let mut choice = |want: &str, text: &str| {
        let on = first.is_some_and(|h| offers(h, want));
        let check = on && !checked;
        checked |= check;
        format!(
            "<label class=\"check\" data-want=\"{want}\"{}><input type=\"radio\" name=\"login\" value=\"{want}\"{}{}> {text}</label>",
            if on { "" } else { " hidden" },
            if check { " checked" } else { "" },
            if on { "" } else { " disabled" },
        )
    };
    let root = choice("root", t("<b>root</b>: can change anything there"));
    let ask = choice(
        "ask",
        t("<b>user, root on approval</b>: each command it wants as root waits for you"),
    );
    let user = choice(
        "user",
        t("<b>user</b>: its own files in /srv/&lt;space&gt; and its own containers"),
    );
    let ro = choice(
        "read-only",
        t("<b>read-only</b>: reads logs and container status; changes nothing"),
    );
    let limits = first.and_then(|h| h.limits.clone()).unwrap_or_default();
    // Options of each agent, shown while it is ticked.
    let opts: String = o
        .agents
        .iter()
        .map(|a| {
            let claude = a == crate::config::CLAUDE;
            let title = tr!(
                "{agent} options",
                agent = match a.as_str() {
                    crate::config::CLAUDE => "Claude Code".to_string(),
                    other => crate::config::agent_title(other),
                }
            );
            let only_claude = if claude {
                format!(
                    "<label>{} <input name=\"rc_name\" \
                     placeholder=\"machine-space\" pattern=\"[A-Za-z0-9_\\-][A-Za-z0-9_.\\-]*\" maxlength=\"64\"></label>\
                     <label class=\"check\"><input type=\"checkbox\" name=\"single\"> {}</label>\
                     <label class=\"check\"><input type=\"checkbox\" name=\"local\"> {}</label>",
                    t("Remote Control name, as the Claude app lists it"),
                    t("One conversation, also typed into on the terminal"),
                    t("No Remote Control: not in the Claude app, only from this hub"),
                )
            } else {
                String::new()
            };
            format!(
                "<details class=\"more\" data-agent=\"{a}\"{}><summary>{title}</summary><div class=\"stack\">{only_claude}\
                 <label>{} <input name=\"args-{a}\" placeholder=\"{}\"></label></div></details>",
                if claude { "" } else { " hidden" },
                t("Extra arguments"),
                if claude { "--permission-mode acceptEdits" } else { "" },
                a = esc(a),
            )
        })
        .collect();
    let taken: Vec<&str> = o.spaces.iter().map(|s| s.name.as_str()).collect();
    format!(
        "<details class=\"card add\"{open}><summary>{new_space}</summary>\
         <form method=\"post\" action=\"/spaces\" class=\"stack\" data-offers data-new-space>{csrf}\
         <div class=\"fields\"><label>{name} <input name=\"name\" required pattern=\"{NAME_PATTERN}\" maxlength=\"32\" \
         autocomplete=\"off\" autocapitalize=\"none\" spellcheck=\"false\" placeholder=\"web-claude\" \
         title=\"{rules}\" data-taken=\"{taken}\"><span class=\"t-bad\" data-name-taken hidden></span>\
         <span class=\"hint\">{rules_hint}</span></label>\
         <label>{machine} <select name=\"host\">{hosts}</select></label></div>\
         <fieldset class=\"agent-pick\"><legend>{agents_word}</legend>{agents}\
         <p class=\"hint\">{agents_hint}</p></fieldset>\
         <fieldset class=\"login-pick\"><legend>{login_word}</legend>\
         {root}<div class=\"fields sub\">{rootsel}<label>{then} <select name=\"then\">\
         <option value=\"user\">{user_word}</option><option value=\"read-only\">{ro_word}</option></select></label></div>\
         {ask}{user}{ro}<p class=\"hint\" data-limits{lim_hidden}>{lim}</p></fieldset>\
         {opts}{code}<div><button class=\"primary\">{create}</button></div></form></details>",
        code = code_field(),
        new_space = t("+ New space"),
        name = t("Name"),
        rules = t(NAME_RULES),
        rules_hint = tr!(
            "{rules}. It is the space's address here (/space/&lt;name&gt;) and its folder on the machines.",
            rules = t(NAME_RULES)
        ),
        machine = t("Machine"),
        agents_word = t("Agents"),
        agents_hint = t("Each runs as a user of its own on this hub (none reads another's sign-in or chats) \
                         and works on the machines as the space does. More can be added later."),
        login_word = t("Login on the machine"),
        then = t("Then"),
        user_word = t("user"),
        ro_word = t("read-only"),
        create = t("Create space"),
        open = if o.spaces.is_empty() { " open" } else { "" },
        csrf = csrf(c),
        rootsel = root_select("8h", false),
        taken = esc(&taken.join(" ")),
        lim_hidden = if limits.is_empty() { " hidden" } else { "" },
        lim = esc(&limits),
    )
}

fn spaces_page(c: &Ctx, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, t("Spaces"), flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let mut b = format!(
        "<h1>{}</h1><p class=\"hint\">{}</p>",
        t("Spaces"),
        t("A space is what AI agents may do on one or more machines: its logins \
           there, keys, firewall rules and secrets. Its agents (Claude, Codex) each run as a user of their own here, \
           with chats of their own. Add machines and agents to a space on its page.")
    );
    if !c.admin {
        b.push_str(&format!(
            "<p class=\"hint\">{}</p>",
            t("These are the spaces you own or that are shared with you. A hub admin makes new ones.")
        ));
    } else if o.hosts.is_empty() {
        b.push_str(&format!(
            "<p>{}</p>",
            t("Add a machine first, under <a href=\"/hosts\">Machines</a>.")
        ));
    } else {
        b.push_str(&new_space_form(c, &o));
    }
    if o.spaces.is_empty() {
        b.push_str(&format!("<p>{}</p>", t("No spaces yet.")));
    } else {
        b.push_str("<div class=\"items\">");
        for s in &o.spaces {
            b.push_str(&space_card(c, s));
        }
        b.push_str("</div>");
    }
    Reply::Html(200, page(c, t("Spaces"), &b, flash))
}

/// A space's page; `archived`: its archived chats are listed too.
fn space_page(c: &Ctx, name: &str, archived: bool, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, name, flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(s) = o.spaces.iter().find(|s| s.name == name) else {
        return Reply::Html(
            404,
            page(c, name, &format!("<h1>{}</h1>", t("No such space")), flash),
        );
    };
    let n = url_encode(&s.name);
    let claude = s.has(crate::config::CLAUDE);
    let codex = !s.bridged.is_empty();
    let several = s.agents.len() > 1;
    use crate::state::Level;
    let lvl = s.level.unwrap_or(Level::Owner);
    let (can_use, can_manage) = (lvl >= Level::Use, lvl >= Level::Manage);
    let mut b = format!(
        "<div class=\"page-head\"><h1><span class=\"dot {}\"></span>{}</h1><div class=\"buttons\">{}{}</div></div>\
         <ul class=\"on-machines\">{}</ul><p class=\"item-meta\">{} · {}{} {}{}</p>",
        map::state_class(&s.state),
        esc(&s.name),
        if can_use { space_controls(c, s) } else { String::new() },
        if can_manage {
            rename_dialog(c, &format!("/space/{n}/rename"), t("Rename space"), "new", &s.name, "", "")
        } else {
            String::new()
        },
        machines_line(s),
        agents_meta(s),
        esc(&state_word(&s.state)),
        s.memory_mb.map(|m| format!(" · {m} MB")).unwrap_or_default(),
        reach_badge(s),
        if lvl < Level::Owner {
            format!(
                " <span class=\"badge\" title=\"{}\">{}</span>",
                tr!(
                    "owned by {owner}",
                    owner = s.owner.as_deref().unwrap_or(t("the hub admins"))
                ),
                level_text(lvl)
            )
        } else {
            String::new()
        },
    );
    if s.machines
        .iter()
        .any(|m| m.tier == crate::state::Tier::Root)
        && s.unattended
    {
        b.push_str(&format!(
            "<p class=\"flash err\">{}</p>",
            t("This space has root and skips permission prompts (its arguments include auto or \
               bypass permission mode, or it allows all its permission requests): its agent changes the \
               machine without asking. Take root back when it is not needed, or have it ask again.")
        ));
    }
    if s.reachable.is_empty() {
        b.push_str(&format!(
            "<p class=\"t-bad\">{}</p>",
            t("It can reach no machine right now (blocked?).")
        ));
    } else if s.reachable.len() > 1 {
        b.push_str(&format!(
            "<p class=\"hint\">{}</p>",
            tr!(
                "Can reach now: {machines}",
                machines = s.reachable.join(", ")
            )
        ));
    }

    // Each agent that needs signing in (in a space of several, the forms
    // say which).
    for a in s
        .agents
        .iter()
        .filter(|a| a.state == "needs login" && can_manage)
    {
        let hidden = if several {
            format!(
                "<input type=\"hidden\" name=\"agent\" value=\"{}\">",
                esc(&a.agent)
            )
        } else {
            String::new()
        };
        if a.sign_in == SignIn::DeviceCode {
            b.push_str(&format!(
                "<section class=\"card attention\" id=\"login\"><h2>{}</h2><p>{}</p><h3>{}</h3><p class=\"hint\">{}</p>\
                 {}<h3>{}</h3><p class=\"hint\">{}</p><form method=\"post\" action=\"/space/{n}/login-key\" class=\"stack\">{}{}\
                 <label>{} <input name=\"key\" type=\"password\" required autocomplete=\"off\" spellcheck=\"false\"></label>\
                 <div><button>{}</button></div></form></section>",
                t("Sign in to Codex"),
                t("Codex signs in once, either way."),
                t("With a ChatGPT account"),
                t("Start, open the page on any device and enter the code shown here. Device code sign-in must be \
                   allowed for your account or workspace (ChatGPT settings, Security)."),
                button(c, &format!("/space/{n}/login"), t("Start sign-in"), "primary", &hidden),
                t("With an OpenAI API key"),
                t("Billed to the key's organization. Give the space a key of its own, with only the permissions \
                   Codex needs, so it can be revoked alone."),
                csrf(c),
                hidden,
                t("API key"),
                t("Sign in with the key"),
            ));
        } else if a.sign_in == SignIn::GoogleLink {
            b.push_str(&format!(
                "<section class=\"card attention\" id=\"login\"><h2>{}</h2><p>{}</p><h3>{}</h3><p class=\"hint\">{}</p>\
                 {}<h3>{}</h3><p class=\"hint\">{}</p><form method=\"post\" action=\"/space/{n}/login-key\" \
                 class=\"stack\">{}{}<label>{} <input name=\"key\" type=\"password\" required autocomplete=\"off\" \
                 spellcheck=\"false\"></label><div><button>{}</button></div></form></section>",
                t("Sign in to Antigravity"),
                t("Antigravity signs in once, either way."),
                t("With a Google account"),
                t("Start, open the Google page on any device, sign in, then paste the code it shows. Google's own \
                   terms apply: one account per person, not shared between people."),
                button(c, &format!("/space/{n}/login"), t("Start sign-in"), "primary", &hidden),
                t("With a Gemini API key"),
                t("From Google AI Studio; billed to its project, or within the free tier's limits. Give the space a \
                   key of its own, so it can be revoked alone."),
                csrf(c),
                hidden,
                t("API key"),
                t("Sign in with the key"),
            ));
        } else if a.agent == crate::config::CLAUDE {
            b.push_str(&format!(
                "<section class=\"card attention\" id=\"login\"><h2>{}</h2><p>{}</p>{}</section>",
                t("Sign in to Claude"),
                t("Claude signs in once. Start, open the link on any device, then paste the code it shows."),
                button(c, &format!("/space/{n}/login"), t("Start sign-in"), "primary", &hidden)
            ));
        }
    }

    // A Claude that lost its sign-in keeps its file, and starts over and
    // over: its terminal is what says so.
    if can_manage
        && s.agents
            .iter()
            .any(|a| a.agent == crate::config::CLAUDE && a.state == "running")
        && get::<String>(
            c,
            Op::SpaceScreen {
                name: s.name.clone(),
                agent: Some(crate::config::CLAUDE.into()),
            },
        )
        .is_ok_and(|screen| ops::says_signed_out(&screen))
    {
        b.push_str(&format!(
            "<section class=\"card attention\" id=\"login\"><h2>{}</h2><p>{}</p>{}</section>",
            t("Claude was signed out"),
            t("Its terminal says it is not signed in, so it cannot start. Sign it in again: open the link on any \
               device, then paste the code it shows."),
            button(
                c,
                &format!("/space/{n}/login"),
                t("Start sign-in"),
                "primary",
                &format!("<input type=\"hidden\" name=\"agent\" value=\"{}\">", crate::config::CLAUDE),
            )
        ));
    }

    if claude {
        b.push_str(&chats_card(c, s));
    }
    if codex && !claude {
        b.push_str("<div id=\"chats\"></div>");
    }
    for a in &s.bridged {
        b.push_str(&codex_chats_card(c, s, a, archived));
    }
    if (claude || codex) && can_use {
        b.push_str(&import_card(c, s));
    }
    if claude || codex {
        b.push_str(&activity_card(c, s));
    }

    // Terminals: each agent's.
    for a in &s.agents {
        let q = if several {
            format!("?agent={}", url_encode(&a.agent))
        } else {
            String::new()
        };
        let hidden = if several {
            format!(
                "<input type=\"hidden\" name=\"agent\" value=\"{}\">",
                esc(&a.agent)
            )
        } else {
            String::new()
        };
        let is_codex = s.is_bridged(&a.agent);
        let keys: String = SPECIAL_KEYS
            .iter()
            .map(|k| {
                format!(
                    "<form method=\"post\" action=\"/space/{n}/send\" class=\"inline send\">{}{hidden}<input type=\"hidden\" name=\"key\" value=\"{k}\"><button>{k}</button></form>",
                    csrf(c)
                )
            })
            .collect();
        let where_chats = if is_codex {
            tr!(
                "{agent} runs here behind the hub's bridge, which logs what happens; talk to it in the chats above.",
                agent = crate::config::agent_title(&a.agent)
            )
        } else if a.agent != crate::config::CLAUDE {
            t("The agent runs here.").to_string()
        } else if s.remote_control {
            tr!(
                "Chats themselves are in the Claude app or claude.ai/code under <b>{name}</b>.",
                name = s.rc_name
            )
        } else {
            t("Remote Control is off: this is the only way in, besides <code>sudo thorn attach</code> on the hub.")
                .to_string()
        };
        let title = if several {
            tr!("Terminal: {agent}", agent = a.agent)
        } else {
            t("Terminal").to_string()
        };
        // Nothing to read or type into while it is stopped.
        if matches!(a.state.as_str(), "stopped" | "unsupported") {
            b.push_str(&format!(
                "<section class=\"card\"><h2>{title}</h2><pre class=\"screen\">({})</pre></section>",
                esc(&state_word(&a.state))
            ));
            continue;
        }
        b.push_str(&format!(
            "<section class=\"card\"><h2>{title}</h2><p class=\"hint\">{} {where_chats}</p>\
             <pre class=\"screen\" data-src=\"/space/{n}/screen{q}\">…</pre>{}{}</section>",
            t("What its terminal shows, refreshed every few seconds."),
            // Signing Claude in again is always at hand: a chat of its can
            // lose its sign-in without the hub seeing it. The others, when
            // something is wrong with them.
            if can_manage
                && a.state != "needs login"
                && (a.agent == crate::config::CLAUDE || a.state != "running")
            {
                button(c, &format!("/space/{n}/login"), t("Sign in again"), "link", &format!(
                    "<input type=\"hidden\" name=\"agent\" value=\"{}\">",
                    esc(&a.agent)
                ))
            } else {
                String::new()
            },
            if can_use && !is_codex && !c.chat {
                unlock_once(c, &format!("/space/{n}/codex-unlock"), &crate::config::agent_title(&a.agent))
            } else if can_use && !is_codex {
                format!(
                    "<form method=\"post\" action=\"/space/{n}/send\" class=\"send typing\">{}{hidden}<input name=\"text\" \
                     placeholder=\"{}\" autocomplete=\"off\"><button>{}</button></form>\
                     <div class=\"buttons keys\">{keys}</div>",
                    csrf(c),
                    t("type a line, Enter sends it"),
                    t("Send"),
                )
            } else {
                String::new()
            }
        ));
    }
    b.push_str(&machines_card(c, s, &o, can_manage));
    b.push_str(&secrets_card(c, s, can_manage));
    if !can_manage {
        return Reply::Html(200, page(c, &s.name, &b, flash));
    }

    // Settings of the space.
    b.push_str("<section class=\"row\">");
    if claude {
        let (text, label, on, class) = if s.remote_control {
            (
                tr!(
                    "Remote Control is on: Claude's chats are in the Claude app and on claude.ai/code under \
                     <b>{name}</b>, through Anthropic (the space connects out, nothing connects in). Turned off, \
                     Claude becomes one conversation reached only from this hub.",
                    name = s.rc_name
                ),
                t("Turn Remote Control off"),
                "off",
                "",
            )
        } else {
            (
                t("Remote Control is off: Claude is one conversation, reached only from this hub (the \
                   terminal above, or <code>sudo thorn attach</code>). It does not show in the Claude app.")
                .to_string(),
                t("Turn Remote Control on"),
                "on",
                "primary",
            )
        };
        let dir = s
            .agent(crate::config::CLAUDE)
            .map(|a| a.dir.clone())
            .unwrap_or_default();
        let shown = if dir == s.rc_name {
            tr!(
                "The Claude app lists it as <b>{name}</b>, an environment named after its folder; \
                 each chat in it shows under the chat's own name. A new name makes a new \
                 environment: the old one stays in the app's list, offline, until Anthropic \
                 clears it (Claude Code has no way to remove it).",
                name = dir
            )
        } else {
            tr!(
                "The Claude app lists it as <b>{name}</b> (its folder's name, from before v0.6). \
                 Give it a Remote Control name to change that.",
                name = dir
            )
        };
        b.push_str(&format!(
            "<section class=\"card\" id=\"claude-app\"><h2>{}</h2><p>{text}</p><p class=\"hint\">{shown}</p>\
             <div class=\"buttons\"><form method=\"post\" action=\"/space/{n}/remote\" class=\"inline\" data-confirm=\"{}\">{}\
             <input type=\"hidden\" name=\"on\" value=\"{on}\"><button class=\"{class}\">{label}</button></form>{}</div></section>",
            t("Claude app"),
            tr!("{action}? The space restarts.", action = label),
            csrf(c),
            rename_dialog(
                c,
                &format!("/space/{n}/rc-name"),
                t("Rename in the Claude app"),
                "rc_name",
                &s.rc_name,
                "",
                ""
            )
        ));
    }
    if s.agents.iter().any(|a| a.remote == Some(Remote::Codex)) {
        b.push_str(&codex_remote_card(c, s));
    }
    for a in s.agents.iter().filter(|a| a.acp) {
        b.push_str(&if a.remote == Some(Remote::Antigravity) {
            antigravity_space_card(c, s, a)
        } else {
            auto_allow_card(c, s, a)
        });
    }
    b.push_str(&agents_card(c, s, &o.agents));
    b.push_str(&sharing_card(c, s, lvl));
    b.push_str(&format!(
        "<section class=\"card danger\"><h2>{}</h2><p>{}</p><form method=\"post\" action=\"/space/{n}/rm\" \
         class=\"stack\" data-confirm=\"{}\">{}<label class=\"check\"><input type=\"checkbox\" name=\"purge\"> \
         {}</label>{}{}<button class=\"danger\">{}</button></form></section></section>",
        t("Delete"),
        t("Stops the space and removes its user. Its files and conversations are archived on the hub unless \
           you purge them."),
        tr!("Delete space {space}?", space = s.name),
        csrf(c),
        t("Also delete its files"),
        {
            let folders: Vec<String> = s
                .machines
                .iter()
                .filter_map(|m| {
                    m.srv
                        .as_ref()
                        .map(|d| tr!("<code>/srv/{folder}</code> on {machine}", folder = d, machine = m.host))
                })
                .collect();
            if folders.is_empty() {
                String::new()
            } else {
                format!(
                    "<label class=\"check\"><input type=\"checkbox\" name=\"purge_data\"> <span>{}</span></label>",
                    tr!(
                        "Also delete its folders, {folders} (kept otherwise)",
                        html folders = folders.join(", ")
                    )
                )
            }
        },
        code_field(),
        t("Delete space"),
    ));
    Reply::Html(200, page(c, &s.name, &b, flash))
}

/// Who else may do what with the space; give it away (its owner).
fn sharing_card(c: &Ctx, s: &SpaceView, lvl: crate::state::Level) -> String {
    use crate::state::Level;
    let n = url_encode(&s.name);
    let accounts = get::<Vec<String>>(c, Op::AccountNames).unwrap_or_default();
    let others: Vec<&String> = accounts
        .iter()
        .filter(|a| s.owner.as_deref() != Some(a.as_str()))
        .collect();
    let list: String = s
        .shares
        .iter()
        .map(|(a, l)| {
            format!(
                "<li>{}</li>",
                match l {
                    crate::state::Level::View => tr!("<b>{account}</b> may view", account = a),
                    crate::state::Level::Use => tr!("<b>{account}</b> may use", account = a),
                    _ => tr!("<b>{account}</b> may manage", account = a),
                }
            )
        })
        .collect();
    let options = |v: &[&String]| -> String {
        v.iter()
            .map(|a| format!("<option>{}</option>", esc(a)))
            .collect()
    };
    let mut out = format!(
        "<section class=\"card\" id=\"sharing\"><h2>{}</h2><p>{}</p><p class=\"hint\">{}</p><ul>{}</ul>",
        t("Sharing"),
        tr!(
            "Owner: <b>{owner}</b>.",
            owner = s.owner.as_deref().unwrap_or(t("the hub admins"))
        ),
        t("<b>View</b>: read its chats, terminal and state. <b>Use</b>: also type into its chats, \
           answer Claude, start and stop chats and the space. <b>Manage</b>: also change its settings and its \
           logins on its machines, share it, delete it. Hub admins may do everything. Every message sent from \
           the hub is recorded with the account that sent it."),
        if list.is_empty() {
            format!("<li>{}</li>", t("Not shared."))
        } else {
            list
        }
    );
    if !others.is_empty() {
        out.push_str(&format!(
            "<form method=\"post\" action=\"/space/{n}/share\" class=\"grid\">{}\
             <label>{} <select name=\"account\">{}</select></label>\
             <label>{} <select name=\"level\"><option value=\"view\">{}</option><option value=\"use\">{}</option>\
             <option value=\"manage\">{}</option><option value=\"none\">{}</option></select></label>\
             {}<button>{}</button></form>",
            csrf(c),
            t("Account"),
            options(&others),
            t("May"),
            t("view"),
            t("use"),
            t("manage"),
            t("nothing (stop sharing)"),
            code_field(),
            t("Share"),
        ));
    }
    if lvl == Level::Owner {
        out.push_str(&format!(
            "<details class=\"sub\"><summary>{}</summary>\
             <form method=\"post\" action=\"/space/{n}/owner\" class=\"grid\" data-confirm=\"{}\">{}\
             <label>{} <select name=\"account\">{}<option value=\"\">{}</option></select></label>\
             {}<button>{}</button></form></details>",
            t("Give it to another account"),
            tr!("Give {space} away? You may still manage it.", space = s.name),
            csrf(c),
            t("To"),
            options(&others),
            t("the hub admins only"),
            code_field(),
            t("Give"),
        ));
    }
    out.push_str("</section>");
    out
}

/// Bringing a chat in from a file.
fn import_card(c: &Ctx, s: &SpaceView) -> String {
    let n = url_encode(&s.name);
    format!(
        "<section class=\"card\" id=\"import\"><h2>{}</h2><p class=\"hint\">{}</p>\
         <form method=\"post\" action=\"/space/{n}/chat-import\" class=\"stack\" data-import>{}\
         <input type=\"file\" name=\"file\" accept=\".jsonl,.json,application/json\" required>\
         <div class=\"buttons\"><button class=\"primary\">{}</button><span class=\"hint import-status\" \
         aria-live=\"polite\"></span></div></form></section>",
        t("Import a chat"),
        t("From a file: a Claude Code transcript (<code>~/.claude/projects/…/ID.jsonl</code> on your computer), \
           a Codex session (<code>~/.codex/sessions/…/rollout-….jsonl</code>), or a chat exported from a hub \
           (JSON, or the OpenAI messages). A Claude transcript comes into Claude whole and goes on as it was; \
           anything else starts a new chat here that reads it. Up to 12 MB here; larger with \
           <code>sudo thorn chat import</code>."),
        csrf(c),
        t("Import"),
    )
}

fn chats_card(c: &Ctx, s: &SpaceView) -> String {
    let n = url_encode(&s.name);
    let chats = match get::<Vec<Chat>>(
        c,
        Op::ChatList {
            name: s.name.clone(),
        },
    ) {
        Ok(v) => v,
        Err(e) => {
            return format!(
                "<section class=\"card\"><h2>{}</h2><p class=\"t-bad\">{}</p></section>",
                t("Chats"),
                esc(&e)
            )
        }
    };
    // One conversation at a time (single mode, or Remote Control off): a
    // new chat, or an earlier one, replaces it. Otherwise chats are started
    // in the Claude app.
    let one = s.mode == crate::state::Mode::Single || !s.remote_control;
    let now = crate::state::now();
    let lvl = s.level.unwrap_or(crate::state::Level::Owner);
    let can_use = lvl >= crate::state::Level::Use;
    let can_manage = lvl >= crate::state::Level::Manage;
    let mut rows = String::new();
    for ch in &chats {
        let id = esc(&ch.id);
        let hidden = format!("<input type=\"hidden\" name=\"id\" value=\"{id}\">");
        let running = ch.running || ch.main || ch.window;
        let delete = if !can_manage {
            String::new()
        } else {
            format!(
            "<form method=\"post\" action=\"/space/{n}/chat-rm\" class=\"inline\" data-confirm=\"{}\">{}\
             {hidden}<button class=\"link danger-text\">{}</button></form>",
            if ch.window {
                tr!("Stop and delete the chat {title}?", title = ch.title)
            } else {
                tr!("Delete the chat {title}?", title = ch.title)
            },
            csrf(c),
            t("Delete"),
        )
        };
        let side = if !can_use {
            if running {
                format!("<span class=\"badge\">{}</span>", t("running now"))
            } else {
                String::new()
            }
        } else if ch.window {
            // Started from the hub: stopped from here too.
            format!(
                "<span class=\"badge{}\">{}</span><form method=\"post\" action=\"/space/{n}/chat-stop\" \
                 class=\"inline\" data-confirm=\"{}\">\
                 {}{hidden}<button class=\"link\">{}</button></form>{delete}",
                if ch.waiting { " warn" } else { "" },
                if ch.waiting {
                    t("waiting for you")
                } else {
                    t("running now")
                },
                t("Stop this chat? It leaves the Claude app; Continue brings it back."),
                csrf(c),
                t("Stop"),
            )
        } else if running {
            let how = if ch.main {
                t("the space runs this chat: start or continue another one to switch")
            } else {
                t("running in the Claude app: end it there to delete it here")
            };
            format!(
                "<span class=\"badge\" title=\"{how}\">{}</span>",
                t("running now")
            )
        } else {
            let confirm = if one {
                t("Continue this chat? The space restarts into it.")
            } else {
                t("Continue this chat? It runs next to the others and shows in the Claude app.")
            };
            format!(
                "<form method=\"post\" action=\"/space/{n}/chat-open\" class=\"inline\" \
                 data-confirm=\"{confirm}\">{}{hidden}<button class=\"link\">{}</button></form>{delete}",
                csrf(c),
                t("Continue"),
            )
        };
        rows.push_str(&format!(
            "<li class=\"chat\"><div class=\"chat-main\"><a class=\"chat-title\" href=\"/space/{n}/chat/{id}\">{}</a>\
             <span class=\"item-meta\">{} · {} · <code>{}</code></span></div>\
             <div class=\"chat-actions\">{side}</div></li>",
            esc(&ch.title),
            ago(now.saturating_sub(ch.modified)),
            size_word(ch.kb),
            esc(&ch.id[..8.min(ch.id.len())]),
        ));
    }
    let (confirm, how) = if one {
        (
            t("The space restarts into it; the current chat stays in the list.").to_string(),
            t("This space runs one chat at a time: start a new one, or continue an earlier one, and the space \
               restarts into it.")
            .to_string(),
        )
    } else {
        (
            t("It runs next to the others and shows in the Claude app.").to_string(),
            tr!(
                "Chats started here run next to the ones from the Claude app, and show there too (under \
                 <b>{name}</b>). They run until closed or the space stops.",
                name = s.rc_name
            ),
        )
    };
    let new_chat = if !can_use {
        String::new()
    } else {
        pop_dialog(
        c,
        &format!("/space/{n}/chat-new"),
        t("+ New chat"),
        "primary",
        t("New chat"),
        &format!(
            "<p class=\"hint\">{}</p>{}<p class=\"hint\">{}</p>",
            esc(&confirm),
            new_chat_fields(crate::config::CLAUDE, c.chat),
            t("The Claude app shows it by the start of its id and this name (<code>9cf982e0 name</code>). \
               To rename it later, type <code>/rename NAME</code> in the chat."),
        ),
        t("Start chat"),
    )
    };
    format!(
        "<section class=\"card\" id=\"chats\"><div class=\"page-head\"><h2>{}</h2>{new_chat}</div>\
         <p class=\"hint\">{how} {}</p>{}</section>",
        if s.agents.len() > 1 { t("Claude chats") } else { t("Chats") },
        t("Newest first, under Claude's name for each (rename one by typing <code>/rename NAME</code> in it). \
           Deleting removes the hub's copy; the Claude app may still list it."),
        if rows.is_empty() {
            format!("<p>{}</p>", t("No chats yet."))
        } else {
            format!("<ul class=\"chats\">{rows}</ul>")
        }
    )
}

// ---------------------------------------------------------------- a chat

/// A chat's id as it may appear in a path.
fn chat_id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// A message to Claude: its text, and the pictures it mentions (added on
/// the chat page, as @.uploads/…) shown instead of named.
fn claude_said_html(n: &str, text: &str) -> String {
    let pics = crate::chat::pictures_in(text);
    let mut said = text.to_string();
    for p in &pics {
        said = said.replacen(&format!("@.uploads/{p}"), "", 1);
    }
    let said = if pics.is_empty() { text } else { said.trim() };
    let files: Vec<String> = pics.iter().map(|p| format!(".uploads/{p}")).collect();
    format!(
        "{}{}",
        if said.is_empty() {
            String::new()
        } else {
            format!("<div class=\"bubble\">{}</div>", esc(said))
        },
        sent_files_html(n, crate::config::CLAUDE, &files)
    )
}

/// Messages that wait until the agent gets to them.
fn queued_html(title: &str, messages: &str, held: &str) -> String {
    format!("<div class=\"queued\"><p class=\"item-meta\">{title}</p>{messages}{held}</div>")
}

/// The items of a chat, as HTML.
fn chat_items_html(n: &str, items: &[crate::chat::Item]) -> String {
    let mut out = String::new();
    for it in items {
        match it.kind.as_str() {
            "user" => out.push_str(&format!(
                "<div class=\"msg user\">{}{}</div>",
                it.by
                    .as_ref()
                    .map(|b| format!("<span class=\"by\">{}</span>", esc(b)))
                    .unwrap_or_default(),
                claude_said_html(n, &it.text)
            )),
            "assistant" => out.push_str(&format!(
                "<div class=\"msg assistant\">{}</div>",
                crate::markdown::to_html(&it.text)
            )),
            "tool" => {
                let name = it.name.as_deref().unwrap_or("tool");
                let body = if matches!(name, "Edit" | "MultiEdit") {
                    it.text
                        .lines()
                        .map(|l| {
                            let class = if l.starts_with("+ ") {
                                "add"
                            } else if l.starts_with("- ") {
                                "del"
                            } else {
                                ""
                            };
                            format!("<span class=\"{class}\">{}</span>\n", esc(l))
                        })
                        .collect::<String>()
                } else {
                    crate::highlight::highlight(&it.lang, &it.text)
                };
                out.push_str(&format!(
                    "<details class=\"tool\"><summary><span class=\"tool-name\">{}</span> <code>{}</code></summary>\
                     <pre class=\"code\">{body}</pre></details>",
                    esc(name),
                    esc(&it.summary)
                ));
            }
            "result" => {
                let lines = it.text.lines().count();
                out.push_str(&format!(
                    "<details class=\"result{}\"><summary>{}</summary><pre class=\"code\">{}</pre></details>",
                    if it.error { " err" } else { "" },
                    if it.error {
                        t("error").to_string()
                    } else if lines == 0 {
                        t("done").to_string()
                    } else if lines == 1 {
                        t("1 line").to_string()
                    } else {
                        tr!("{n} lines", n = lines)
                    },
                    esc(&it.text)
                ));
            }
            _ => out.push_str(&format!("<div class=\"msg note\">{}</div>", esc(&it.text))),
        }
    }
    out
}

/// "claude-opus-5-5" as "Opus 5.5" (and older names, aliases).
fn model_label(id: &str) -> String {
    let id = id.split('[').next().unwrap_or(id);
    let id = id.strip_prefix("claude-").unwrap_or(id);
    let mut name = String::new();
    let mut version = Vec::new();
    for part in id.split('-') {
        if part.chars().all(|c| c.is_ascii_digit()) {
            if part.len() <= 2 {
                version.push(part);
            }
        } else if name.is_empty() {
            let mut c = part.chars();
            name = c
                .next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default();
        }
    }
    if version.is_empty() {
        name
    } else {
        format!("{name} {}", version.join("."))
    }
}

/// What the model button says: the model of the latest answer (else the
/// space's setting), and the effort level if one is set.
fn model_button(model: &str, setting: &str, effort: &str) -> String {
    let m = if !model.is_empty() {
        model_label(model)
    } else if !setting.is_empty() {
        model_label(setting)
    } else {
        t("Default model").into()
    };
    if effort.is_empty() {
        m
    } else {
        format!("{m} · {effort}")
    }
}

/// What the chat's terminal is doing, with what can be done about it.
fn chat_state_html(c: &Ctx, n: &str, id: &str, feed: &crate::chat::Feed) -> String {
    // Pressing keys needs this browser unlocked, and leave to use the space.
    let may = c.chat && may_use(feed);
    let key = |k: &str, label: &str, class: &str| {
        format!(
            "<form method=\"post\" action=\"/space/{n}/chat/{id}/key\" class=\"inline chat-key\">{}\
             <input type=\"hidden\" name=\"key\" value=\"{}\"><button class=\"{class}\">{}</button></form>",
            csrf(c),
            esc(k),
            esc(label)
        )
    };
    let sc = &feed.screen;
    let back_to = format!("/space/{n}/chat/{id}");
    let asks: String = feed.asks.iter().map(|a| ask_card(c, a, &back_to)).collect();
    let state = match sc.state.as_str() {
        "busy" => format!(
            "<div class=\"chat-state busy\"><span class=\"dot\"></span>{}{}</div>",
            t("Claude is working"),
            if may && feed.typing {
                key("Escape", t("Stop"), "")
            } else {
                String::new()
            }
        ),
        "asking" => {
            let buttons: String = if may {
                sc.choices
                    .iter()
                    .map(|(k, label)| key(k, &format!("{k}. {label}"), if k == "1" { "primary" } else { "" }))
                    .collect()
            } else {
                String::new()
            };
            format!(
                "<div class=\"chat-state asking\"><b>{}</b><pre class=\"code\">{}</pre>\
                 <div class=\"choices\">{buttons}</div>{}</div>",
                t("Claude is asking"),
                esc(&sc.question),
                if may {
                    format!(
                        "<p class=\"hint\">{}</p>",
                        t("Read it, then pick. Messages wait until it is answered.")
                    )
                } else {
                    String::new()
                }
            )
        }
        "stopped" if !may_use(feed) => format!(
            "<div class=\"chat-state\">{}</div>",
            t("This chat is not running.")
        ),
        "stopped" => format!(
            "<div class=\"chat-state\">{} <form method=\"post\" action=\"/space/{n}/chat-open\" \
             class=\"inline\">{}<input type=\"hidden\" name=\"id\" value=\"{id}\"><button>{}</button></form></div>",
            t("This chat is not running."),
            csrf(c),
            t("Continue it"),
        ),
        "elsewhere" => format!(
            "<div class=\"chat-state\">{}</div>",
            t("This chat runs in the Claude app: read along here, type there (or end it there and continue it here).")
        ),
        _ => String::new(),
    };
    let queued = if feed.queued.is_empty() {
        String::new()
    } else {
        let messages: String = feed
            .queued
            .iter()
            .map(|m| format!("<div class=\"msg user\">{}</div>", claude_said_html(n, m)))
            .collect();
        queued_html(
            t("Queued: Claude reads it when it gets to it."),
            &messages,
            "",
        )
    };
    format!("{asks}{state}{queued}")
}

/// One root command asked for: what, where, why to look twice, and (while
/// it waits, for an unlocked browser) approve and refuse.
fn ask_card(c: &Ctx, a: &crate::asks::Ask, back_to: &str) -> String {
    let input = if a.input_len > 0 {
        format!(
            "<details open><summary>{}</summary><pre class=\"code\">{}</pre></details>",
            if (a.input.len() as u64) < a.input_len {
                tr!(
                    "Its standard input ({n} bytes, the first 1 MB)",
                    n = a.input_len
                )
            } else {
                tr!("Its standard input ({n} bytes)", n = a.input_len)
            },
            esc(&a.input)
        )
    } else {
        String::new()
    };
    let flags: String = a
        .flags
        .iter()
        .map(|f| format!("<li>{}</li>", esc(f)))
        .collect();
    let flags = if flags.is_empty() {
        String::new()
    } else {
        format!("<ul class=\"flags t-bad\">{flags}</ul>")
    };
    let status = match (a.state.as_str(), a.rc) {
        ("waiting", _) => t("waiting").to_string(),
        ("done", Some(rc)) => tr!(
            "ran, exit {rc}; approved by {account}",
            rc = rc,
            account = a.by
        ),
        ("done", None) => tr!("ran; approved by {account}", account = a.by),
        ("approved", _) => tr!("approved by {account}", account = a.by),
        ("denied", _) if a.reason.is_empty() => tr!("refused by {account}", account = a.by),
        ("denied", _) => tr!(
            "refused by {account}: {reason}",
            account = a.by,
            reason = a.reason
        ),
        (s, _) => esc(s),
    };
    let actions = if !a.waiting() {
        String::new()
    } else if !c.chat {
        format!(
            "<p class=\"hint\">{}</p>",
            t("To approve or refuse, unlock this browser first (as for typing into chats: open a chat and unlock it).")
        )
    } else {
        format!(
            "<div class=\"buttons\"><form method=\"post\" action=\"/approvals/{id}/approve\" class=\"inline\" \
             data-confirm=\"{confirm}\">{csrf}<input type=\"hidden\" name=\"back\" value=\"{back}\">\
             <button class=\"danger\">{approve}</button></form>\
             <form method=\"post\" action=\"/approvals/{id}/deny\" class=\"inline\">{csrf}\
             <input type=\"hidden\" name=\"back\" value=\"{back}\"><input name=\"reason\" placeholder=\"{why}\">\
             <button>{refuse}</button></form></div>",
            id = esc(&a.id),
            confirm = tr!("Run this as root on {machine}?", machine = a.host),
            approve = t("Approve: run as root"),
            why = t("why not (optional)"),
            refuse = t("Refuse"),
            csrf = csrf(c),
            back = esc(back_to)
        )
    };
    format!(
        "<article class=\"item ask\"><div class=\"item-head\"><a class=\"item-name\" href=\"/space/{}\">{}</a>\
         <span class=\"badge admin\">{}</span><span class=\"badge\">{status}</span></div>\
         <p class=\"item-meta\">{} · {}</p><pre class=\"code\">{}</pre>{input}{flags}{actions}</article>",
        url_encode(&a.space),
        esc(&a.space),
        tr!("root on {machine}", machine = a.host),
        tr!("asked {when} · in <code>{dir}</code>", html when = when_utc(a.time), dir = a.cwd),
        esc(&a.id),
        esc(&a.cmd)
    )
}

fn not_found(c: &Ctx, flash: &Flash) -> Reply {
    Reply::Html(
        404,
        page(
            c,
            t("Not found"),
            &format!("<h1>{}</h1>", t("Not found")),
            flash,
        ),
    )
}

fn approvals_page(c: &Ctx, flash: &Flash) -> Reply {
    let asks = match get::<Vec<crate::asks::Ask>>(c, Op::AskList { all: true }) {
        Ok(v) => v,
        Err(e) => {
            return Reply::Html(
                500,
                page(
                    c,
                    t("Approvals"),
                    &format!("<pre class=\"flash err\">{}</pre>", esc(&e)),
                    flash,
                ),
            )
        }
    };
    let (waiting, done): (Vec<_>, Vec<_>) = asks.iter().partition(|a| a.waiting());
    let mut b = format!(
        "<h1>{}</h1><p class=\"hint\">{}</p>",
        t("Approvals"),
        t("Spaces with root on approval ask here for each command they want run as root. What you approve \
           runs exactly as shown, with the input shown. Unanswered asks lapse after 10 minutes.")
    );
    if waiting.is_empty() {
        b.push_str(&format!("<p>{}</p>", t("Nothing is waiting.")));
    }
    for a in &waiting {
        b.push_str(&ask_card(c, a, "/approvals"));
    }
    if !done.is_empty() {
        b.push_str(&format!("<h2>{}</h2>", t("Earlier")));
        for a in done.iter().take(50) {
            b.push_str(&ask_card(c, a, "/approvals"));
        }
    }
    Reply::Html(200, page(c, t("Approvals"), &b, flash))
}

/// The account may type into the space's chats.
fn may_use(feed: &crate::chat::Feed) -> bool {
    feed.level.map_or(true, |l| l >= crate::state::Level::Use)
}

fn chat_page(c: &Ctx, name: &str, id: &str, flash: &Flash) -> Reply {
    if !chat_id_ok(id) {
        return not_found(c, flash);
    }
    let n = url_encode(name);
    let feed = match get::<crate::chat::Feed>(
        c,
        Op::ChatFeed {
            name: name.into(),
            id: id.into(),
            from: None,
            before: None,
        },
    ) {
        Ok(f) => f,
        Err(e) => {
            let body = format!(
                "<p><a href=\"/space/{n}#chats\">← {}</a></p><section class=\"card\"><p class=\"t-bad\">{}</p></section>",
                esc(name),
                esc(&e)
            );
            return Reply::Html(404, page(c, t("Chat"), &body, flash));
        }
    };
    let commands = get::<Vec<crate::chat::SlashCommand>>(c, Op::ChatCommands { name: name.into() })
        .unwrap_or_default();
    let slash: String = commands
        .iter()
        .map(|x| {
            format!(
                "<li><button type=\"button\" data-cmd=\"/{}\"><b>/{}</b> <span>{}</span></button></li>",
                esc(&x.name),
                esc(&x.name),
                esc(&x.about)
            )
        })
        .collect();
    let models: String = crate::chat::MODELS
        .iter()
        .map(|m| {
            format!(
                "<button type=\"button\" data-send=\"/model {m}\" data-model=\"{m}\">{}</button>",
                model_label(m)
            )
        })
        .collect();
    let efforts: String = crate::chat::EFFORTS
        .iter()
        .map(|e| {
            let label = match *e {
                "xhigh" => t("Extra high"),
                "max" => t("Max"),
                "low" => t("Low"),
                "medium" => t("Medium"),
                "high" => t("High"),
                _ => t("Auto"),
            };
            format!("<button type=\"button\" data-send=\"/effort {e}\" data-effort=\"{e}\">{label}</button>")
        })
        .collect();
    let composer = if !may_use(&feed) {
        format!(
            "<p class=\"hint\">{}</p>",
            t("You may read this chat; typing into it needs <b>use</b> of the space.")
        )
    } else if !feed.typing {
        String::new()
    } else if !c.chat {
        format!(
            "<form method=\"post\" action=\"/space/{n}/chat/{id}/unlock\" class=\"card stack chat-unlock\">{}\
             <h2>{}</h2><p class=\"hint\">{}</p>\
             <label>{} <input name=\"password\" type=\"password\" autocomplete=\"current-password\" required></label>\
             {}<div><button class=\"primary\">{}</button></div></form>",
            csrf(c),
            t("Type into chats from this browser"),
            t("A message here is a message from you, to a Claude that can change your machines. Confirm it is \
               you, once for this browser: it stays unlocked as long as a login lasts \
               (<code>web.session_hours</code>), and the Account page lists it."),
            t("Password"),
            code_field(),
            t("Unlock"),
        )
    } else {
        format!(
            "<form method=\"post\" action=\"/space/{n}/chat/{id}/send\" id=\"composer\" class=\"composer\">{}\
             <div id=\"attached\" class=\"attached\"></div>\
             <div class=\"composer-row\">\
             <div class=\"plus-wrap\"><button type=\"button\" class=\"plus\" id=\"plus\" aria-label=\"{add}\" hidden>+</button>\
             <div class=\"plus-menu\" id=\"plus-menu\" hidden>\
             <button type=\"button\" data-act=\"file\">{files}</button>\
             <button type=\"button\" data-act=\"slash\">{slash_word}</button></div></div>\
             <textarea name=\"text\" id=\"chat-text\" rows=\"1\" placeholder=\"{placeholder}\" required></textarea>\
             <button class=\"primary send\">{send}</button></div>\
             <div class=\"composer-foot\"><div class=\"model-wrap\">\
             <button type=\"button\" class=\"link model-btn\" id=\"model-btn\" data-model=\"{}\" data-effort=\"{}\" hidden>{}</button>\
             <div class=\"plus-menu model-menu\" id=\"model-menu\" hidden><p class=\"menu-h\">{model}</p>{models}\
             <p class=\"menu-h\">{effort}</p>{efforts}</div></div></div>\
             <input type=\"file\" id=\"chat-file\" multiple hidden>\
             <ul class=\"slash\" id=\"slash\" hidden>{slash}</ul></form>",
            csrf(c),
            esc(if feed.model.is_empty() { &feed.model_setting } else { &feed.model }),
            esc(&feed.effort),
            esc(&model_button(&feed.model, &feed.model_setting, &feed.effort)),
            add = t("Add"),
            files = t("Add files or photos"),
            slash_word = t("Slash commands"),
            placeholder = t("Message Claude; / for commands"),
            send = t("Send"),
            model = t("Model"),
            effort = t("Effort"),
        )
    };
    let body = format!(
        "<div class=\"chat-page\" data-feed=\"/space/{n}/chat/{id}/feed\" data-offset=\"{}\" data-csrf=\"{}\">\
         <div class=\"page-head\"><div><p class=\"crumbs\"><a href=\"/space/{n}#chats\">← {}</a></p>\
         <h1 class=\"chat-h\">{}</h1></div><div class=\"buttons\">{}<code class=\"hint\">{}</code></div></div>\
         <div class=\"chat-log\" id=\"chat-log\" aria-live=\"polite\" translate=\"no\">{}{}</div>\
         <div id=\"chat-state\">{}</div>{composer}</div>",
        feed.offset,
        esc(&c.csrf),
        esc(name),
        esc(if feed.title.is_empty() { t("Chat") } else { feed.title.as_str() }),
        (if feed.level >= Some(crate::state::Level::Manage) {
            move_pop(c, name, &format!("/space/{n}/chat/{id}"), true)
        } else {
            String::new()
        }) + &export_pop(&format!("/space/{n}/chat/{id}")),
        esc(&id[..8.min(id.len())]),
        if feed.cut {
            format!(
                "<p class=\"older\"><button type=\"button\" class=\"link\" id=\"chat-older\" data-start=\"{}\">\
                 {}</button></p>",
                feed.start,
                t("Load earlier messages")
            )
        } else {
            String::new()
        },
        chat_items_html(&url_encode(name), &feed.items),
        chat_state_html(c, &n, id, &feed),
    );
    Reply::Html(
        200,
        page(
            c,
            if feed.title.is_empty() {
                t("Chat")
            } else {
                feed.title.as_str()
            },
            &body,
            flash,
        ),
    )
}

/// Moves a chat (form field `to`) and opens it where it went.
fn chat_moved(
    c: &Ctx,
    name: &str,
    id: &str,
    agent: Option<&str>,
    form: &HashMap<String, String>,
    here: &str,
) -> Reply {
    match get::<crate::migrate::Moved>(
        c,
        Op::ChatMove {
            name: name.into(),
            agent: agent.map(String::from),
            id: id.into(),
            bridged: agent.is_some(),
            to: f(form, "to").into(),
        },
    ) {
        Ok(m) => back(
            &m.page(),
            Ok(if !m.note.is_empty() {
                m.note.clone()
            } else if m.carried {
                trt!(
                    "carried over from {space}: this chat reads the old one, which stays there",
                    space = name
                )
            } else {
                trt!("moved here from {space}", space = name)
            }),
        ),
        Err(e) => back(here, Err(e)),
    }
}

/// A button that pops up the other spaces to move a chat to.
fn move_pop(c: &Ctx, name: &str, here: &str, claude_chat: bool) -> String {
    let Ok(o) = get::<Overview>(c, Op::Overview) else {
        return String::new();
    };
    let options: String = o
        .spaces
        .iter()
        .filter(|s| {
            s.name != name && !matches!(s.level, Some(l) if l < crate::state::Level::Manage)
        })
        .filter(|s| s.has(crate::config::CLAUDE) || !s.bridged.is_empty())
        .map(|s| {
            let how = if claude_chat && s.has(crate::config::CLAUDE) {
                t("moves whole")
            } else {
                t("carried over")
            };
            format!(
                "<option value=\"{}\">{} ({}; {how})</option>",
                esc(&s.name),
                esc(&s.name),
                esc(&s
                    .agents
                    .iter()
                    .map(|a| a.agent.as_str())
                    .collect::<Vec<_>>()
                    .join(", "))
            )
        })
        .collect();
    if options.is_empty() {
        return String::new();
    }
    pop_dialog(
        c,
        &format!("{here}/move"),
        t("Move"),
        "",
        t("Move to another space"),
        &format!(
            "<label>{} <select name=\"to\">{options}</select></label><p class=\"hint\">{}</p>",
            t("Space"),
            t("A Claude chat moves whole to a space with Claude: it leaves this one, and goes on there as it \
               was. Otherwise it is carried over: a new chat there gets all of this one as a file and goes on \
               from it; this chat stays here.")
        ),
        t("Move"),
    )
}

/// A button that pops up the export formats; the file comes from `here`/export.
fn export_pop(here: &str) -> String {
    let options: String = crate::export::FORMATS
        .iter()
        .enumerate()
        .map(|(i, f)| {
            format!(
                "<label class=\"check\"><input type=\"radio\" name=\"format\" value=\"{}\"{}> {}</label>",
                f.0,
                if i == 0 { " checked" } else { "" },
                esc(if f.0 == "openai" {
                    t("Chat messages (OpenAI format)")
                } else {
                    f.1
                })
            )
        })
        .collect();
    format!(
        "<details class=\"pop\"><summary class=\"btn\">{export}</summary>\
         <form method=\"get\" action=\"{}/export\" class=\"stack pop-body\" role=\"dialog\" aria-label=\"{export}\">\
         <h2>{}</h2><p class=\"hint\">{}</p>\
         {options}<div class=\"buttons\"><button class=\"primary\">{}</button>\
         <button type=\"button\" class=\"link\" data-close hidden>{}</button></div></form></details>",
        esc(here),
        t("Export this chat"),
        t("The whole chat as one file. Secrets the hub knows are masked."),
        t("Download"),
        t("Cancel"),
        export = t("Export"),
    )
}

fn chat_export(
    c: &Ctx,
    name: &str,
    id: &str,
    agent: Option<&str>,
    query: &HashMap<String, String>,
) -> Reply {
    let ok = if agent.is_some() {
        crate::codex::id_ok(id)
    } else {
        chat_id_ok(id)
    };
    let format = query.get("format").map_or("md", |f| f.as_str());
    let Ok((_, _, kind, _)) = crate::export::format(format) else {
        return Reply::Text(t("no such format").into());
    };
    if !ok {
        return Reply::Text(t("no such chat").into());
    }
    let t = match get::<crate::export::Transcript>(
        c,
        Op::ChatExport {
            name: name.into(),
            agent: agent.map(String::from),
            id: id.into(),
            bridged: agent.is_some(),
        },
    ) {
        Ok(t) => t,
        Err(e) => return Reply::Text(e),
    };
    match crate::export::render(&t, format) {
        Ok(body) => Reply::Download(kind, crate::export::file_name(&t, format), body),
        Err(e) => Reply::Text(format!("{e:#}")),
    }
}

fn chat_feed(c: &Ctx, name: &str, id: &str, query: &HashMap<String, String>) -> Reply {
    if !chat_id_ok(id) {
        return Reply::Json(404, "{\"error\":\"no such chat\"}".into());
    }
    let from = query.get("from").and_then(|f| f.parse().ok());
    let before = query.get("before").and_then(|f| f.parse().ok());
    match get::<crate::chat::Feed>(
        c,
        Op::ChatFeed {
            name: name.into(),
            id: id.into(),
            from,
            before,
        },
    ) {
        Ok(feed) if before.is_some() => Reply::Json(
            200,
            serde_json::json!({
                "html": chat_items_html(&url_encode(name), &feed.items),
                "start": feed.start,
                "cut": feed.cut,
            })
            .to_string(),
        ),
        Ok(feed) => Reply::Json(
            200,
            serde_json::json!({
                "html": chat_items_html(&url_encode(name), &feed.items),
                "offset": feed.offset,
                "reset": feed.reset,
                "state": feed.screen.state,
                "state_html": chat_state_html(c, &url_encode(name), id, &feed),
                "title": feed.title,
                "model": feed.model,
                "model_label": if feed.model.is_empty() { String::new() } else { model_label(&feed.model) },
                "effort": feed.effort,
            })
            .to_string(),
        ),
        Err(e) => Reply::Json(400, serde_json::json!({ "error": e }).to_string()),
    }
}

fn chat_post(c: &Ctx, name: &str, id: &str, action: &str, form: &HashMap<String, String>) -> Reply {
    if !chat_id_ok(id) {
        return Reply::Json(404, "{\"error\":\"no such chat\"}".into());
    }
    let here = format!("/space/{}/chat/{id}", url_encode(name));
    let js = f(form, "js") == "1";
    let answer = |r: std::result::Result<serde_json::Value, String>, ok: &str| -> Reply {
        if js {
            match r {
                Ok(v) => Reply::Json(200, serde_json::json!({ "ok": ok, "data": v }).to_string()),
                Err(e) => Reply::Json(400, serde_json::json!({ "error": e }).to_string()),
            }
        } else {
            back(&here, r.map(|_| ok.to_string()))
        }
    };
    match action {
        "unlock" => match get::<serde_json::Value>(
            c,
            Op::ChatUnlock {
                password: f(form, "password").into(),
                code: f(form, "code").into(),
            },
        ) {
            Ok(v) => {
                let token = v["token"].as_str().unwrap_or("");
                let age = v["max_age"].as_u64().unwrap_or(24 * 3600);
                Reply::Redirect(
                    format!("{here}?ok={}", url_encode(t("unlocked"))),
                    Some(format!(
                        "{CHAT_COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={age}"
                    )),
                )
            }
            Err(e) => back(&here, Err(e)),
        },
        "move" => chat_moved(c, name, id, None, form, &here),
        "send" => answer(
            get(
                c,
                Op::ChatSend {
                    name: name.into(),
                    id: id.into(),
                    text: f(form, "text").into(),
                },
            ),
            t("sent"),
        ),
        "key" => answer(
            get(
                c,
                Op::ChatKey {
                    name: name.into(),
                    id: id.into(),
                    key: f(form, "key").into(),
                },
            ),
            t("pressed"),
        ),
        "chat-upload" => answer(
            get(
                c,
                Op::ChatUpload {
                    name: name.into(),
                    id: id.into(),
                    filename: f(form, "filename").into(),
                    data: f(form, "data").into(),
                },
            ),
            t("saved"),
        ),
        _ => Reply::Json(404, "{\"error\":\"no such action\"}".into()),
    }
}

/// "read-only", "user" or "root" (a login, a usual access) in the page's
/// language.
fn tier_word(s: &str) -> String {
    match s {
        "read-only" => t("read-only").to_string(),
        "user" => t("user").to_string(),
        other => other.to_string(),
    }
}

/// A space's secrets: names, where they are, set or replace one (never
/// shown again), remove one.
fn secrets_card(c: &Ctx, s: &SpaceView, can_manage: bool) -> String {
    let list = get::<Vec<crate::secrets::View>>(
        c,
        Op::SecretList {
            name: s.name.clone(),
        },
    )
    .unwrap_or_default();
    if list.is_empty() && !can_manage {
        return String::new();
    }
    let n = url_encode(&s.name);
    let rows: String = list
        .iter()
        .map(|v| {
            let mut badges = String::new();
            if let Some(l) = &v.meta.leaked {
                badges.push_str(&format!(
                    " <span class=\"badge bad\" title=\"{}\">{}</span>",
                    esc(&format!("{} ({})", l.place, when_utc(l.at))),
                    t("seen in a chat: replace it")
                ));
            }
            if v.due {
                badges.push_str(&format!(
                    " <span class=\"badge warn\">{}</span>",
                    t("time to replace it")
                ));
            }
            if !v.waiting.is_empty() {
                badges.push_str(&format!(
                    " <span class=\"badge\">{}</span>",
                    tr!("not yet on {machines}", machines = v.waiting.join(", "))
                ));
            }
            let url = if v.meta.url.is_empty() {
                String::new()
            } else {
                format!(
                    " · <a href=\"{}\" rel=\"noreferrer noopener\" target=\"_blank\">{}</a>",
                    esc(&v.meta.url),
                    t("make a new one")
                )
            };
            let rm = if can_manage {
                format!(
                    "<details class=\"pop\"><summary class=\"btn\">{remove}</summary><div class=\"pop-body\">\
                     <form method=\"post\" action=\"/space/{n}/secret-rm\" class=\"stack\">{}\
                     <input type=\"hidden\" name=\"secret\" value=\"{}\"><h2>{}</h2>\
                     <p>{}</p>{}<div class=\"buttons\"><button class=\"danger\">{remove}</button></div>\
                     </form></div></details>",
                    csrf(c),
                    esc(&v.meta.name),
                    tr!("Remove {name}", name = v.meta.name),
                    tr!("From the hub and from {machines}.", machines = v.meta.hosts.join(", ")),
                    code_field(),
                    remove = t("Remove"),
                )
            } else {
                String::new()
            };
            format!(
                "<li class=\"chat\"><div class=\"chat-main\"><span class=\"chat-title\"><code>{}</code>{badges}</span>\
                 <span class=\"item-meta\">{}{url}{}</span></div>\
                 <div class=\"chat-actions\">{rm}</div></li>",
                esc(&v.meta.name),
                tr!(
                    "{path} on {machines} · version {version}, set {when}",
                    path = v.path,
                    machines = v.meta.hosts.join(", "),
                    version = v.meta.version,
                    html when = when_utc(v.meta.set_at)
                ),
                if v.meta.note.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", esc(&v.meta.note))
                },
            )
        })
        .collect();
    let rows = if rows.is_empty() {
        format!("<p>{}</p>", t("No secrets yet."))
    } else {
        format!("<ul class=\"chats\">{rows}</ul>")
    };
    let form = if can_manage {
        let hosts: String = s
            .machines
            .iter()
            .map(|m| {
                format!(
                    "<label class=\"check\"><input type=\"checkbox\" name=\"host-{0}\" value=\"1\" checked> {0}</label>",
                    esc(&m.host)
                )
            })
            .collect();
        format!(
            "<details class=\"card add\"><summary>{}</summary>\
             <form method=\"post\" action=\"/space/{n}/secret-set\" class=\"stack\" autocomplete=\"off\">{}\
             <p class=\"hint\">{}</p>\
             <div class=\"fields\"><label>{} <input name=\"secret\" required pattern=\"[a-z0-9][a-z0-9_\\-]{{0,39}}\" \
             placeholder=\"resend\"></label>\
             <label>{} <input name=\"restart\" placeholder=\"{}\"></label></div>\
             <label>{} <textarea name=\"value\" rows=\"2\" required spellcheck=\"false\" class=\"secret-value\"></textarea></label>\
             <div>{} {hosts}</div>\
             <div class=\"fields\"><label>{} <input name=\"url\" type=\"url\" placeholder=\"{}\"></label>\
             <label>{} <input name=\"remind\" type=\"number\" min=\"0\" max=\"3650\" value=\"90\"></label></div>\
             <label>{} <input name=\"note\" maxlength=\"500\" placeholder=\"{}\"></label>\
             {}<div><button class=\"primary\">{}</button></div></form></details>",
            t("+ Set a secret"),
            csrf(c),
            t("A new name adds one; an existing name replaces its value. The value is not shown again, on any page."),
            t("Name"),
            t("Restart when it changes"),
            t("shop.service (optional)"),
            t("Value"),
            t("Machines"),
            t("Where to make a new one"),
            t("https://… (optional)"),
            t("Remind to replace it after (days)"),
            t("Note"),
            t("what it may do, e.g. sending only, for shop.example.com"),
            code_field(),
            t("Set"),
        )
    } else {
        String::new()
    };
    format!(
        "<section class=\"card\" id=\"secrets\"><h2>{}</h2><p class=\"hint\">{}</p>{rows}{form}</section>",
        t("Secrets"),
        tr!(
            "Keys and passwords this space's programs use. Each goes to its machines as a file only this space's \
             logins read (<code>{dir}/&lt;space&gt;/&lt;name&gt;</code>); the space's instructions name it and say \
             how to use it, never its value. If a value shows up in a chat, it is masked here, marked, and you are \
             notified: replace it. Give each the least it needs (a sending-only key, one domain).",
            dir = crate::secrets::REMOTE_DIR
        )
    )
}

/// The space's machines: how it logs in to each, root there, changing
/// either, taking a machine from it; and (hub admins) adding one.
fn machines_card(c: &Ctx, s: &SpaceView, o: &Overview, can_manage: bool) -> String {
    use crate::state::Tier;
    let n = url_encode(&s.name);
    let several = s.machines.len() > 1;
    let mut out = format!(
        "<section class=\"card\" id=\"machines\"><h2>{}</h2><p class=\"hint\">{}</p>",
        t("Machines"),
        if several {
            tr!(
                "This space works on {n} machines. Each machine has its own login for it; one space at a time may \
                 have root on a machine.",
                n = s.machines.len()
            )
        } else {
            t("This space works on one machine. Each machine has its own login for it; one space at a time may \
               have root on a machine.")
            .to_string()
        }
    );
    for m in &s.machines {
        let h = o.hosts.iter().find(|h| h.name == m.host);
        let tiers = h.map(|h| h.tiers.clone()).unwrap_or_default();
        let hidden = format!(
            "<input type=\"hidden\" name=\"host\" value=\"{}\">",
            esc(&m.host)
        );
        let login = if m.login.is_empty() {
            format!("<b>{}</b>", t("no login yet"))
        } else {
            format!("<b>{}</b>", esc(&m.login))
        };
        let what = match m.tier {
            Tier::ReadOnly => t("reads logs and container status, and changes nothing"),
            Tier::User => t("an ordinary user: its own files and containers, no sudo"),
            Tier::Root => t("can change anything there"),
        };
        let mut text = format!(
            "<p>{}</p>",
            tr!(
                "Logs in as {login} ({tier}): {what}.",
                html login = login,
                tier = tier_word(&m.tier.to_string()),
                what = what
            )
        );
        match &m.root {
            Some(r) => {
                let until = match r.until {
                    Some(u) => tr!(
                        "Root until {when} ({left} left), then it logs in as {access}.",
                        html when = when_utc(u),
                        left = crate::ops::describe_left(u, crate::state::now()),
                        access = tier_word(&m.access.to_string())
                    ),
                    None if r.ask => t(
                        "Root on approval: each command it wants as root waits for you \
                                        (<a href=\"/approvals\">Approvals</a>), until taken back.",
                    )
                    .into(),
                    None => t("Root until taken back.").into(),
                };
                text.push_str(&format!("<p class=\"t-bad\">{until}</p>"));
            }
            None => text.push_str(&format!(
                "<p class=\"hint\">{}</p>",
                tr!(
                    "Its usual login there: <b>{access}</b>.",
                    access = tier_word(&m.access.to_string())
                )
            )),
        }
        // Who else has root there.
        let holder = o
            .spaces
            .iter()
            .find(|x| x.name != s.name && x.machine(&m.host).is_some_and(|y| y.root.is_some()));
        if let Some(x) = holder {
            text.push_str(&format!(
                "<p class=\"hint\">{}</p>",
                tr!(
                    "{space} has root on {machine} now; one space at a time may.",
                    space = x.name,
                    machine = m.host
                )
            ));
        }
        if let Some(d) = &m.srv {
            text.push_str(&format!(
                "<p class=\"hint\">{}</p>",
                tr!("Its folder there: <code>/srv/{folder}</code>.", folder = d)
            ));
        }
        let mut actions = String::new();
        if m.root.is_some() {
            actions.push_str(&format!(
                "<form method=\"post\" action=\"/space/{n}/root-off\" class=\"inline\" data-confirm=\"{}\">\
                 {}{hidden}<button class=\"danger\">{}</button></form>",
                tr!(
                    "Take root on {machine} back now? What it runs as root there is cut off.",
                    machine = m.host
                ),
                csrf(c),
                t("Take root back")
            ));
        }
        if can_manage {
            let usual: Vec<Tier> = tiers.iter().copied().filter(|t| *t != Tier::Root).collect();
            if usual.len() > 1 {
                let opts: String = usual
                    .iter()
                    .map(|tier| {
                        format!(
                            "<option value=\"{tier}\"{}>{}</option>",
                            if m.access.tier() == *tier {
                                " selected"
                            } else {
                                ""
                            },
                            esc(&tier_word(&tier.to_string()))
                        )
                    })
                    .collect();
                actions.push_str(&pop_dialog(
                    c,
                    &format!("/space/{n}/access"),
                    t("Usual login…"),
                    "",
                    &trt!("Usual login on {machine}", machine = m.host),
                    &format!(
                        "{hidden}<p class=\"hint\">{}</p>\
                         <label>{} <select name=\"access\">{opts}</select></label>{}",
                        t("Applies at once: its open connections close; the space and its chats go on. Going up \
                           to user takes a code; going down does not."),
                        t("Login"),
                        code_field()
                    ),
                    t("Change"),
                ));
            }
            if tiers.contains(&Tier::Root) {
                let take = match holder {
                    Some(x) => format!(
                        "<label class=\"check\"><input type=\"checkbox\" name=\"take\" value=\"1\" required> {}</label>",
                        tr!(
                            "Take root from {space} (it goes back to its usual login there)",
                            space = x.name
                        )
                    ),
                    None => String::new(),
                };
                actions.push_str(&pop_dialog(
                    c,
                    &format!("/space/{n}/root"),
                    if m.root.is_some() { t("Change root time…") } else { t("Root for…") },
                    if m.root.is_some() || holder.is_some() { "" } else { "primary" },
                    &trt!("Root on {machine}", machine = m.host),
                    &format!(
                        "{hidden}<p class=\"hint\">{}</p>{}{take}{}",
                        tr!(
                            "It can change anything on {machine} until then, through <code>sudo</code> on its own \
                             login. When the time is up it goes back to its usual login ({access}); its chats go on.",
                            machine = m.host,
                            access = tier_word(&m.access.to_string())
                        ),
                        root_select("8h", h.is_some_and(|h| h.ask)),
                        code_field()
                    ),
                    t("Give root"),
                ));
            }
            if several {
                actions.push_str(&format!(
                    "<form method=\"post\" action=\"/space/{n}/disconnect\" class=\"inline\" data-confirm=\"{}\">\
                     {}{hidden}<button class=\"link\">{}</button></form>",
                    tr!(
                        "Take {machine} from {space}? Its root and logins there go; its folder there stays.",
                        machine = m.host,
                        space = s.name
                    ),
                    csrf(c),
                    t("Remove from this space")
                ));
            }
        }
        let note = match h {
            Some(h) if h.setup.is_none() && h.user == "root" => format!(
                "<p class=\"hint\">{}</p>",
                tr!(
                    "{machine} is not set up for logins of each space's own yet, so its spaces have root or \
                     nothing. Set it up on <a href=\"{url}\">its page</a>.",
                    machine = h.name,
                    url = format!("/host/{}", url_encode(&h.name))
                )
            ),
            Some(h) if h.setup.is_none() => format!(
                "<p class=\"hint\">{}</p>",
                tr!(
                    "blackthorn reaches {machine} as {user}, so its spaces log in as that user and get no root. \
                     See <a href=\"{url}\">its page</a> for more.",
                    machine = h.name,
                    user = h.user,
                    url = format!("/host/{}", url_encode(&h.name))
                )
            ),
            _ => String::new(),
        };
        out.push_str(&format!(
            "<div class=\"machine\"><h3>{}<a href=\"/host/{}\">{}</a> {}</h3>{text}{note}<div class=\"buttons\">{actions}</div></div>",
            link_icon(m),
            url_encode(&m.host),
            esc(&m.host),
            machine_badge(m)
        ));
    }
    let free: Vec<&HostView> = o.hosts.iter().filter(|h| !s.on(&h.name)).collect();
    if c.admin && !free.is_empty() {
        let first = free[0];
        let hosts: String = free
            .iter()
            .enumerate()
            .map(|(i, h)| host_option(h, i == 0))
            .collect();
        // The usual logins; the script keeps to those the machine offers.
        let mut picked = false;
        let mut access = String::new();
        for want in ["user", "read-only"] {
            let on = offers(first, want);
            access.push_str(&format!(
                "<option value=\"{want}\"{}{}>{}</option>",
                if on && !picked { " selected" } else { "" },
                if on { "" } else { " disabled hidden" },
                esc(&tier_word(want))
            ));
            picked |= on;
        }
        // Reached only as root, not set up: its spaces log in as root.
        if !picked {
            access = format!(
                "<option value=\"user\" selected>{}</option>",
                t("root (all it has)")
            );
        }
        let limits = first.limits.clone().unwrap_or_default();
        out.push_str(&format!(
            "<form method=\"post\" action=\"/space/{n}/connect\" class=\"grid add-machine\" data-offers>{}\
             <label>{} <select name=\"host\">{hosts}</select></label>\
             <label>{} <select name=\"access\">{access}</select></label>{}<button>{}</button></form>\
             <p class=\"hint\" data-limits{}>{}</p>\
             <p class=\"hint\">{}</p>",
            csrf(c),
            t("Add a machine"),
            t("Login"),
            code_field(),
            t("Add"),
            if limits.is_empty() { " hidden" } else { "" },
            esc(&limits),
            t("Its chats can then work on that machine too. Root there is given separately, for a time."),
        ));
    }
    out.push_str("</section>");
    out
}

/// A time as "2026-11-24 18:00 UTC".
fn when_utc(t: u64) -> String {
    let s = crate::ops::rfc3339(t);
    format!("{} UTC", s.get(..16).unwrap_or(&s).replace('T', " "))
}

fn activity_card(c: &Ctx, s: &SpaceView) -> String {
    let entries = match get::<Vec<crate::activity::Entry>>(
        c,
        Op::Activity {
            name: s.name.clone(),
            limit: 30,
        },
    ) {
        Ok(v) => v,
        Err(e) => {
            return format!(
                "<section class=\"card\" id=\"activity\"><h2>{}</h2><p class=\"t-bad\">{}</p></section>",
                t("Activity"),
                esc(&e)
            )
        }
    };
    let now = crate::state::now();
    let rows: String = entries
        .iter()
        .map(|e| {
            if !e.by.is_empty() {
                return format!(
                    "<li class=\"act by\"><span class=\"item-meta\">{} · {}</span>{}</li>",
                    ago(now.saturating_sub(e.t)),
                    if e.msg.is_empty() {
                        tr!("chat <code>{chat}</code> · <b>{account}</b>", chat = e.chat, account = e.by)
                    } else {
                        tr!("chat <code>{chat}</code> · <b>{account}</b> sent", chat = e.chat, account = e.by)
                    },
                    if e.msg.is_empty() {
                        format!("<span>{}</span>", esc(&e.note))
                    } else {
                        format!("<pre class=\"cmd\">{}</pre>", esc(&e.msg))
                    }
                );
            }
            if !e.note.is_empty() {
                return format!(
                    "<li class=\"act note\"><span class=\"item-meta\">{} · {}</span><span class=\"t-bad\">{}</span></li>",
                    ago(now.saturating_sub(e.t)),
                    tr!("chat {chat}", chat = e.chat),
                    esc(&e.note)
                );
            }
            format!(
                "<li class=\"act\"><span class=\"item-meta\">{} · {}</span><pre class=\"cmd\">{}</pre></li>",
                ago(now.saturating_sub(e.t)),
                match e.host() {
                    Some(h) => tr!("chat <code>{chat}</code> · on <b>{machine}</b>", chat = e.chat, machine = h),
                    None => tr!("chat <code>{chat}</code>", chat = e.chat),
                },
                esc(&e.cmd)
            )
        })
        .collect();
    format!(
        "<section class=\"card\" id=\"activity\"><h2>{}</h2><p class=\"hint\">{}</p>{}</section>",
        t("Activity"),
        tr!(
            "The commands its chats ran, newest first, copied every minute into a log on the hub that the space \
             cannot change (all of it: <code>sudo thorn log {space}</code>). Machines with logins of each space's \
             own also keep their own record, which only root there reads: \
             <code>/var/log/blackthorn/commands.log</code>.",
            space = s.name
        ),
        if rows.is_empty() {
            format!("<p>{}</p>", t("Nothing yet."))
        } else {
            format!("<ul class=\"acts\">{rows}</ul>")
        }
    )
}

fn duration_select(options: &[&str], default: &str, forever: bool) -> String {
    let mut o: String = options
        .iter()
        .map(|d| {
            format!(
                "<option{}>{d}</option>",
                if *d == default { " selected" } else { "" }
            )
        })
        .collect();
    if forever {
        o.push_str(&format!(
            "<option value=\"forever\">{}</option>",
            t("until removed")
        ));
    }
    format!(
        "<label>{} <select name=\"duration\">{o}</select></label>",
        t("For")
    )
}

fn space_post(c: &Ctx, name: &str, action: &str, form: &HashMap<String, String>) -> Reply {
    let here = format!("/space/{}", url_encode(name));
    // Which of its agents, where it matters (None: each, or its first).
    let agent = opt(form, "agent");
    // Kept through the sign-in pages.
    let agent_field = agent
        .as_deref()
        .map(|a| {
            format!(
                "<input type=\"hidden\" name=\"agent\" value=\"{}\">",
                esc(a)
            )
        })
        .unwrap_or_default();
    let control = |a: Action| {
        let r = get::<Vec<String>>(
            c,
            Op::SpaceControl {
                action: a,
                names: vec![name.to_string()],
                agent: agent.clone(),
            },
        );
        back(&here, r.map(|v| v.join("; ")))
    };
    match action {
        "secret-set" => back(
            &format!("{here}#secrets"),
            get::<Vec<String>>(
                c,
                Op::SecretSet {
                    name: name.into(),
                    secret: f(form, "secret").trim().into(),
                    value: f(form, "value").into(),
                    options: crate::secrets::Options {
                        hosts: form
                            .iter()
                            .filter(|(k, v)| k.starts_with("host-") && v.as_str() == "1")
                            .map(|(k, _)| k["host-".len()..].to_string())
                            .collect(),
                        restart: f(form, "restart").trim().into(),
                        url: f(form, "url").trim().into(),
                        note: f(form, "note").trim().into(),
                        remind_days: f(form, "remind").trim().parse().unwrap_or(0),
                    },
                    code: f(form, "code").into(),
                },
            )
            .map(|r| {
                trt!(
                    "secret {name} set: {result}",
                    name = f(form, "secret").trim(),
                    result = r.join("; ")
                )
            }),
        ),
        "secret-rm" => back(
            &format!("{here}#secrets"),
            get::<Vec<String>>(
                c,
                Op::SecretRm {
                    name: name.into(),
                    secret: f(form, "secret").into(),
                    code: f(form, "code").into(),
                },
            )
            .map(|r| {
                trt!(
                    "secret {name} removed: {result}",
                    name = f(form, "secret"),
                    result = r.join("; ")
                )
            }),
        ),
        "codex-new" => codex_new(c, name, form),
        "chat-import" => {
            let r = get::<crate::migrate::Moved>(
                c,
                Op::ChatImport {
                    name: name.into(),
                    filename: f(form, "filename").into(),
                    data: f(form, "data").into(),
                },
            );
            match r {
                Ok(m) => Reply::Json(
                    200,
                    serde_json::json!({ "ok": t("imported"), "data": m.page() }).to_string(),
                ),
                Err(e) => Reply::Json(400, serde_json::json!({ "error": e }).to_string()),
            }
        }
        "codex-unlock" => unlock(c, form, &here),
        "start" => control(Action::Start),
        "stop" => control(Action::Stop),
        "restart" => control(Action::Restart),
        "send" => {
            let text = opt(form, "text").or_else(|| form.get("text").cloned().filter(|t| !t.is_empty()));
            let key = opt(form, "key");
            let r = get::<serde_json::Value>(
                c,
                Op::SpaceSend {
                    name: name.into(),
                    agent: agent.clone(),
                    enter: text.is_some(),
                    text,
                    key,
                },
            );
            back(&here, r.map(|_| t("sent").into()))
        }
        "login" => match get::<ops::LoginStarted>(
            c,
            Op::LoginStart {
                name: name.into(),
                agent: agent.clone(),
            },
        ) {
            Ok(ops::LoginStarted {
                url,
                code: Some(code),
            }) => Reply::Html(
                200,
                page(
                    c,
                    t("Sign in"),
                    &format!(
                        "<section class=\"card narrow\"><h1>{}</h1><ol class=\"steps\">\
                         <li><a class=\"btn primary\" href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">{}</a> {}</li>\
                         <li>{}</li>\
                         <li><form method=\"post\" action=\"/space/{}/login-finish\" class=\"stack\">{}{agent_field}\
                         <button class=\"primary\">{}</button></form></li></ol>\
                         <p class=\"hint\">{}</p>{}</section>",
                        tr!("Sign in {space}", space = name),
                        esc(&url),
                        t("Open the sign-in page"),
                        login_host_note(&url),
                        tr!(
                            "Sign in, then enter this code there: <code class=\"big-code\">{code}</code>",
                            code = code
                        ),
                        url_encode(name),
                        csrf(c),
                        t("I entered it"),
                        t("The code works for a few minutes. Codex finishes by itself once it is entered."),
                        button(c, &format!("/space/{}/login-cancel", url_encode(name)), t("Cancel"), "link", &agent_field)
                    ),
                    &Flash::default(),
                ),
            ),
            Ok(ops::LoginStarted { url, code: None }) => Reply::Html(
                200,
                page(
                    c,
                    t("Sign in"),
                    &format!(
                        "<section class=\"card narrow\"><h1>{}</h1><ol class=\"steps\">\
                         <li><a class=\"btn primary\" href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">{}</a> {}</li>\
                         <li>{}</li><li><form method=\"post\" \
                         action=\"/space/{}/login-finish\" class=\"stack\">{}{agent_field}<label>{} <input name=\"code\" required \
                         autocomplete=\"off\"></label><button class=\"primary\">{}</button></form></li></ol>{}</section>",
                        tr!("Sign in {space}", space = name),
                        esc(&url),
                        t("Open the sign-in page"),
                        login_host_note(&url),
                        t("Sign in, then copy the code it shows."),
                        url_encode(name),
                        csrf(c),
                        t("Code"),
                        t("Finish"),
                        button(c, &format!("/space/{}/login-cancel", url_encode(name)), t("Cancel"), "link", &agent_field)
                    ),
                    &Flash::default(),
                ),
            ),
            Err(e) => back(&here, Err(e)),
        },
        "login-finish" => {
            let r = get::<serde_json::Value>(
                c,
                Op::LoginFinish {
                    name: name.into(),
                    agent: agent.clone(),
                    code: f(form, "code").into(),
                },
            );
            back(&here, r.map(|_| t("signed in; it is starting").into()))
        }
        "login-key" => {
            let r = get::<serde_json::Value>(
                c,
                Op::LoginApiKey {
                    name: name.into(),
                    agent: agent.clone(),
                    key: f(form, "key").into(),
                },
            );
            back(&here, r.map(|_| t("signed in; it is starting").into()))
        }
        "login-cancel" => {
            let r = get::<serde_json::Value>(
                c,
                Op::LoginCancel {
                    name: name.into(),
                    agent: agent.clone(),
                },
            );
            back(&here, r.map(|_| t("sign-in cancelled").into()))
        }
        "rename" => {
            let new = f(form, "new").trim().to_string();
            match get::<bool>(
                c,
                Op::SpaceRename {
                    old: name.into(),
                    new: new.clone(),
                    rc_name: None,
                    code: f(form, "code").into(),
                },
            ) {
                Ok(restarted) => back(
                    &format!("/space/{}", url_encode(&new)),
                    Ok(if restarted {
                        t("renamed and restarted with the new Remote Control name; the old one \
                           stays in the Claude app, offline")
                        .into()
                    } else {
                        t("renamed").into()
                    }),
                ),
                Err(e) => back(&here, Err(e)),
            }
        }
        "rm" => {
            let r = get::<Option<String>>(
                c,
                Op::SpaceRm {
                    name: name.into(),
                    purge: f(form, "purge") == "on",
                    purge_data: f(form, "purge_data") == "on",
                    code: f(form, "code").into(),
                },
            );
            match r {
                Ok(Some(p)) => back(
                    "/spaces",
                    Ok(trt!("deleted {space}; files archived in {path}", space = name, path = p)),
                ),
                Ok(None) => back("/spaces", Ok(trt!("deleted {space}", space = name))),
                Err(e) => back(&here, Err(e)),
            }
        }
        "agent-add" => {
            let a = f(form, "add").trim().to_string();
            back(
                &format!("{here}#agents"),
                get::<String>(
                    c,
                    Op::AgentAdd {
                        name: name.into(),
                        agent: a,
                        code: f(form, "code").into(),
                    },
                ),
            )
        }
        "agent-rm" => {
            let a = f(form, "agent").trim().to_string();
            let r = get::<Option<String>>(
                c,
                Op::AgentRm {
                    name: name.into(),
                    agent: a.clone(),
                    purge: f(form, "purge") == "on",
                    code: f(form, "code").into(),
                },
            );
            back(
                &format!("{here}#agents"),
                r.map(|p| match p {
                    Some(p) => trt!("{agent} removed; its files are archived in {path}", agent = a, path = p),
                    None => trt!("{agent} removed with its files", agent = a),
                }),
            )
        }
        "remote" => {
            let on = f(form, "on") == "on";
            back(
                &format!("{here}#claude-app"),
                get::<bool>(
                    c,
                    Op::SpaceRemote {
                        name: name.into(),
                        on,
                    },
                )
                .map(|restarted| {
                    match (on, restarted) {
                        (true, true) => t("Remote Control on; the space restarted"),
                        (true, false) => t("Remote Control on"),
                        (false, true) => t("Remote Control off; the space restarted"),
                        (false, false) => t("Remote Control off"),
                    }
                    .to_string()
                }),
            )
        }
        "auto-allow" => {
            let Some(allow) = crate::state::AutoAllow::parse(f(form, "allow")) else {
                return back(&format!("{here}#permissions"), Err(t("pick one").to_string()));
            };
            back(
                &format!("{here}#permissions"),
                get::<String>(
                    c,
                    Op::AgentAutoAllow {
                        name: name.into(),
                        agent: agent.clone(),
                        allow,
                        code: f(form, "code").into(),
                    },
                )
                .map(|_| t("Saved").to_string()),
            )
        }
        "antigravity-remote" => {
            let on = f(form, "on") == "on";
            back(
                &format!("{here}#antigravity-app"),
                get::<()>(
                    c,
                    Op::AntigravityRemoteSet {
                        name: name.into(),
                        on,
                    },
                )
                .map(|()| {
                    if on {
                        t("Remote Control on")
                    } else {
                        t("Remote Control off")
                    }
                    .to_string()
                }),
            )
        }
        "antigravity-name" => back(
            &format!("{here}#antigravity-app"),
            get::<String>(
                c,
                Op::AntigravityName {
                    name: name.into(),
                    app_name: f(form, "app_name").into(),
                    code: f(form, "code").into(),
                },
            )
            .map(|shown| trt!("The Antigravity app lists it as {name}", name = shown)),
        ),
        "codex-remote" => {
            let on = f(form, "on") == "on";
            back(
                &format!("{here}#codex-app"),
                get::<bool>(
                    c,
                    Op::CodexRemoteSet {
                        name: name.into(),
                        on,
                    },
                )
                .map(|restarted| {
                    match (on, restarted) {
                        (true, true) => t("Remote Control on; Codex restarted"),
                        (true, false) => t("Remote Control on"),
                        (false, true) => t("Remote Control off; Codex restarted"),
                        (false, false) => t("Remote Control off"),
                    }
                    .to_string()
                }),
            )
        }
        "codex-pair" => back(
            &format!("{here}#codex-app"),
            get::<crate::codex::Pairing>(
                c,
                Op::CodexPair {
                    name: name.into(),
                    code: f(form, "code").into(),
                },
            )
            .map(|p| {
                let left = p.expires - i64::try_from(crate::state::now()).unwrap_or(0);
                if left > 0 {
                    trt!(
                        "Pairing code {code}: enter it in the Codex app, Settings › Connections, add a device, \
                         within {n} minutes",
                        code = p.code,
                        n = (left + 59) / 60
                    )
                } else {
                    trt!(
                        "Pairing code {code}: enter it in the Codex app, Settings › Connections, add a device",
                        code = p.code
                    )
                }
            }),
        ),
        "codex-unpair" => back(
            &format!("{here}#codex-app"),
            get::<()>(
                c,
                Op::CodexUnpair {
                    name: name.into(),
                    device: f(form, "device").into(),
                },
            )
            .map(|_| t("device removed: it can no longer reach this space").to_string()),
        ),
        "rc-name" => back(
            &format!("{here}#claude-app"),
            get::<bool>(
                c,
                Op::SpaceRename {
                    old: name.into(),
                    new: name.into(),
                    rc_name: Some(f(form, "rc_name").trim().to_string()),
                    code: f(form, "code").into(),
                },
            )
            .map(|restarted| {
                if restarted {
                    t("Remote Control name changed; the space restarted under it. The old \
                       name stays in the Claude app, offline")
                    .into()
                } else {
                    t("Remote Control name changed").into()
                }
            }),
        ),
        "share" => back(
            &format!("{here}#sharing"),
            get::<String>(
                c,
                Op::SpaceShare {
                    name: name.into(),
                    account: f(form, "account").into(),
                    level: match f(form, "level") {
                        "none" => None,
                        l => match l.parse() {
                            Ok(l) => Some(l),
                            Err(e) => return back(&here, Err(format!("{e}"))),
                        },
                    },
                    code: f(form, "code").into(),
                },
            ),
        ),
        "owner" => back(
            &format!("{here}#sharing"),
            get::<String>(
                c,
                Op::SpaceOwner {
                    name: name.into(),
                    account: opt(form, "account"),
                    code: f(form, "code").into(),
                },
            ),
        ),
        "chat-new" | "chat-open" => {
            let r = get::<ops::ChatOpened>(
                c,
                Op::ChatOpen {
                    name: name.into(),
                    id: (action == "chat-open").then(|| f(form, "id").to_string()),
                    title: (action == "chat-new").then(|| f(form, "title").to_string()),
                },
            );
            match r {
                // On to the chat's own page.
                Ok(o) => {
                    let text = f(form, "text").trim();
                    if action == "chat-new" && !text.is_empty() {
                        let sent = get::<serde_json::Value>(
                            c,
                            Op::ChatSend {
                                name: name.into(),
                                id: o.id.clone(),
                                text: text.into(),
                            },
                        );
                        let to = format!("{here}/chat/{}", url_encode(&o.id));
                        return back(
                            &to,
                            match sent {
                                Ok(_) => Ok(t("new chat started with your message").into()),
                                Err(e) => Err(trt!(
                                    "the chat started, but the message was not sent ({error}): send it here",
                                    error = e
                                )),
                            },
                        );
                    }
                    let new = action == "chat-new";
                    let m = match (new, o.window, o.restarted) {
                        (true, true, _) => t("new chat started; it shows in the Claude app too"),
                        (true, false, true) => t("new chat started; the space restarted into it"),
                        (true, false, false) => t("new chat started; it runs when the space starts"),
                        (false, true, _) => t("back in that chat; it shows in the Claude app too"),
                        (false, false, true) => t("back in that chat; the space restarted into it"),
                        (false, false, false) => t("back in that chat; it runs when the space starts"),
                    };
                    back(
                        &format!("{here}/chat/{}", url_encode(&o.id)),
                        Ok(m.to_string()),
                    )
                }
                Err(e) => back(&format!("{here}#chats"), Err(e)),
            }
        }
        "root" => back(
            &format!("{here}#machines"),
            get::<String>(
                c,
                Op::SpaceRoot {
                    name: name.into(),
                    host: opt(form, "host"),
                    duration: root_value(form),
                    take: f(form, "take") == "1",
                    code: f(form, "code").into(),
                },
            ),
        ),
        "root-off" if f(form, "host") == "*" => {
            // Every machine it has root on.
            let hosts: Vec<String> = get::<Overview>(c, Op::Overview)
                .ok()
                .and_then(|o| o.spaces.into_iter().find(|s| s.name == name))
                .map(|s| {
                    s.machines
                        .into_iter()
                        .filter(|m| m.root.is_some())
                        .map(|m| m.host)
                        .collect()
                })
                .unwrap_or_default();
            let mut done = Vec::new();
            for h in hosts {
                match get::<String>(
                    c,
                    Op::SpaceRootOff {
                        name: name.into(),
                        host: Some(h),
                    },
                ) {
                    Ok(m) => done.push(m),
                    Err(e) => return back(&here, Err(e)),
                }
            }
            back(&here, Ok(done.join("; ")))
        }
        "root-off" => back(
            &format!("{here}#machines"),
            get::<String>(
                c,
                Op::SpaceRootOff {
                    name: name.into(),
                    host: opt(form, "host"),
                },
            ),
        ),
        "access" => back(
            &format!("{here}#machines"),
            get::<String>(
                c,
                Op::SpaceAccess {
                    name: name.into(),
                    host: opt(form, "host"),
                    access: parse_usual(f(form, "access")),
                    code: f(form, "code").into(),
                },
            ),
        ),
        "connect" => back(
            &format!("{here}#machines"),
            get::<String>(
                c,
                Op::SpaceConnect {
                    name: name.into(),
                    host: f(form, "host").into(),
                    access: parse_usual(f(form, "access")),
                    code: f(form, "code").into(),
                },
            ),
        ),
        "disconnect" => back(
            &format!("{here}#machines"),
            get::<String>(
                c,
                Op::SpaceDisconnect {
                    name: name.into(),
                    host: f(form, "host").into(),
                },
            ),
        ),
        "chat-rm" => back(
            &format!("{here}#chats"),
            get::<String>(
                c,
                Op::ChatRm {
                    name: name.into(),
                    id: f(form, "id").into(),
                },
            )
            .map(|_| t("chat deleted").into()),
        ),
        "chat-stop" => back(
            &format!("{here}#chats"),
            get::<String>(
                c,
                Op::ChatStop {
                    name: name.into(),
                    id: f(form, "id").into(),
                },
            )
            .map(|_| t("chat stopped").into()),
        ),
        _ => back(&here, Err(t("unknown action").into())),
    }
}

fn hosts_page(c: &Ctx, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, t("Machines"), flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let mut b = format!("<h1>{}</h1>", t("Machines"));
    b.push_str(&format!(
        "<details class=\"card add\"{}><summary>{}</summary><p class=\"hint\">{}</p>\
         <form method=\"post\" action=\"/hosts/scan\" class=\"stack\">{}<div class=\"fields\"><label>{} <input name=\"name\" required \
         placeholder=\"fig\"></label><label>{} <input name=\"target\" required placeholder=\"user@100.80.0.3\"></label>\
         <label class=\"narrow\">{} <input name=\"port\" value=\"22\" inputmode=\"numeric\"></label></div>\
         <div><button class=\"primary\">{}</button></div></form></details>",
        if o.hosts.is_empty() { " open" } else { "" },
        t("+ Add a machine"),
        t("Linux or macOS with an SSH server, by IP address (its tailnet address works well). Next you check \
           that blackthorn reached the right machine."),
        csrf(c),
        t("Name"),
        t("Login"),
        t("Port"),
        t("Next: check it is the right machine"),
    ));
    if o.hosts.is_empty() {
        b.push_str(&format!("<p>{}</p>", t("No machines yet.")));
    } else {
        b.push_str("<div class=\"items\">");
        for h in &o.hosts {
            b.push_str(&host_card(h));
        }
        b.push_str("</div>");
    }
    Reply::Html(200, page(c, t("Machines"), &b, flash))
}

fn host_card(h: &HostView) -> String {
    format!(
        "<article class=\"item\"><div class=\"item-head\"><span class=\"dot {}\"></span>\
         <a class=\"item-name\" href=\"/host/{}\">{}</a>{}</div>\
         <p class=\"item-meta\">{}@{}{} · {}</p><p class=\"item-meta\">{}</p><p class=\"{}\">{}</p>{}</article>",
        if h.blocked { "bad" } else { "ok" },
        url_encode(&h.name),
        esc(&h.name),
        match &h.readonly {
            Some(u) => format!(
                "<span class=\"badge ro\">{}</span>",
                tr!("read-only login: {user}", user = u)
            ),
            None => String::new(),
        } + &if h.open_from {
            format!(
                " <span class=\"badge warn\" title=\"{}\">{}</span>",
                t("Its key lines work from anywhere: the hub reaches it through NAT."),
                t("no address limit")
            )
        } else {
            String::new()
        },
        esc(&h.user),
        h.address,
        if h.port == 22 { String::new() } else { format!(":{}", h.port) },
        h.os,
        if h.spaces.is_empty() {
            t("spaces: none").to_string()
        } else {
            tr!("spaces: {names}", names = h.spaces.join(", "))
        },
        if h.blocked { "t-bad" } else { "item-meta" },
        esc(&h.status),
        h.clock
            .as_ref()
            .map(|p| format!("<p class=\"t-bad\">{}</p>", esc(&capital(p))))
            .unwrap_or_default(),
    )
}

/// The text with its first letter a capital.
fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

const FINGERPRINT_CMD: &str =
    "for f in /etc/ssh/ssh_host_*_key.pub; do ssh-keygen -lf \"$f\"; done";
/// The same on Windows (OpenSSH keeps its host keys in ProgramData).
const FINGERPRINT_CMD_WIN: &str =
    "Get-ChildItem C:\\ProgramData\\ssh\\ssh_host_*_key.pub | ForEach-Object { ssh-keygen -lf $_.FullName }";

/// "Is this really <name>?": the host key fingerprints, how to compare them,
/// and the form that accepts them.
fn keys_confirm(
    c: &Ctx,
    name: &str,
    scan: &Scan,
    action: &str,
    hidden: &str,
    accept: &str,
    cancel: &str,
) -> String {
    let fps: String = scan
        .fingerprints
        .iter()
        .map(|f| format!("<li><code>{}</code></li>", esc(f)))
        .collect();
    let form = |extra: &str| {
        format!(
            "<form method=\"post\" action=\"{}\" class=\"stack\">{}{hidden}\
             <input type=\"hidden\" name=\"keys\" value=\"{}\">{extra}{}<button class=\"primary\">{}</button></form>",
            esc(action),
            csrf(c),
            esc(&serde_json::to_string(&scan.host_keys).unwrap_or_default()),
            code_field(),
            esc(accept),
        )
    };
    let addr = esc(&format!("{}:{}", scan.address, scan.port));
    match scan.same {
        // A move to an address where the same machine answers: its keys
        // are the ones recorded, nothing to compare by hand.
        Some(true) => {
            return format!(
                "<section class=\"card narrow\"><h1>{}</h1><p>{}</p>\
                 <ul class=\"fingerprints\">{fps}</ul>{}<p><a href=\"{}\">{}</a></p></section>",
                tr!("It is {name}", name = name),
                tr!(
                    "blackthorn reached <code>{addr}</code>, and the machine there shows the host keys recorded for \
                     {name} (every SSH server has its own, like an ID card): it is the same machine.",
                    html addr = addr,
                    name = name
                ),
                form(""),
                esc(cancel),
                t("Cancel"),
            );
        }
        // Another machine answers there, or this one was reinstalled.
        Some(false) => {
            return format!(
                "<section class=\"card narrow\"><h1>{}</h1>\
                 <p class=\"t-bad\">{}</p><ul class=\"fingerprints\">{fps}</ul>\
                 <p>{}</p>{}<p class=\"hint\">{}</p>{}{}</section>",
                tr!("That is not {name}", name = name),
                tr!(
                    "The machine at <code>{addr}</code> shows other host keys than the ones recorded for {name}: \
                     it is another machine (a typo, a wrong address, someone in between), unless {name} was \
                     reinstalled and has new keys.",
                    html addr = addr,
                    name = name
                ),
                tr!(
                    "<a href=\"{url}\">Stop here</a> unless you know {name} was reinstalled. Then, on {name} \
                     itself, run this and compare its lines with the ones above:",
                    url = cancel,
                    name = name
                ),
                copyable("fpcmd", FINGERPRINT_CMD),
                t("On Windows, in PowerShell as administrator:"),
                copyable("fpcmdwin", FINGERPRINT_CMD_WIN),
                form(&format!(
                    "<label class=\"check\"><input type=\"checkbox\" name=\"new_keys\" value=\"1\" required> {}</label>",
                    tr!("{name} was reinstalled, and these are its new keys", name = name)
                )),
            );
        }
        None => {}
    }
    format!(
        "<section class=\"card narrow\"><h1>{title}</h1>\
         <p>{reached}</p><ul class=\"fingerprints\">{fps}</ul>\
         <p>{differ}</p>\
         <ol class=\"steps\"><li>{run}{cmd}<p class=\"hint\">{win}</p>{wcmd}</li>\
         <li><form method=\"post\" action=\"{action}\" class=\"stack\">{csrf}{hidden}\
         <input type=\"hidden\" name=\"keys\" value=\"{keys}\">{code}<button class=\"primary\">{accept}</button></form></li></ol>\
         <p><a href=\"{cancel}\">{nomatch}</a></p></section>",
        title = tr!("Is this really {name}?", name = name),
        reached = tr!(
            "blackthorn reached <code>{addr}</code>. Every SSH server has its own <b>host keys</b>, like an ID \
             card, and these are the fingerprints of the ones it showed:",
            html addr = addr
        ),
        differ = tr!(
            "If something else answered at that address (a typo, another machine, someone in between), they \
             would differ. Once you accept them, blackthorn refuses to talk to {name} if they ever change.",
            name = name
        ),
        run = tr!(
            "On {name} itself, run this and compare its lines with the ones above (on Linux or macOS):",
            name = name
        ),
        win = t("On Windows, in PowerShell as administrator:"),
        nomatch = t("They do not match: stop here"),
        cmd = copyable("fpcmd", FINGERPRINT_CMD),
        wcmd = copyable("fpcmdwin", FINGERPRINT_CMD_WIN),
        action = esc(action),
        csrf = csrf(c),
        keys = esc(&serde_json::to_string(&scan.host_keys).unwrap_or_default()),
        code = code_field(),
        accept = tr!("They match: {action}", action = accept),
        cancel = esc(cancel),
    )
}

fn host_scan(c: &Ctx, form: &HashMap<String, String>) -> Reply {
    let name = f(form, "name").trim().to_string();
    let target = f(form, "target").trim().to_string();
    let port: u16 = f(form, "port").trim().parse().unwrap_or(22);
    match get::<Scan>(
        c,
        Op::HostScan {
            target: target.clone(),
            port,
        },
    ) {
        Ok(scan) => {
            let hidden = format!(
                "<input type=\"hidden\" name=\"name\" value=\"{}\"><input type=\"hidden\" name=\"target\" value=\"{}\">\
                 <input type=\"hidden\" name=\"port\" value=\"{port}\">",
                esc(&name),
                esc(&target)
            );
            let b = keys_confirm(
                c,
                &name,
                &scan,
                "/hosts",
                &hidden,
                &trt!("add {name}", name = name),
                "/hosts",
            );
            Reply::Html(200, page(c, t("Check the machine"), &b, &Flash::default()))
        }
        Err(e) => back("/hosts", Err(e)),
    }
}

fn host_page(c: &Ctx, name: &str, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, name, flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(h) = o.hosts.iter().find(|h| h.name == name) else {
        return Reply::Html(
            404,
            page(
                c,
                name,
                &format!("<h1>{}</h1>", t("No such machine")),
                flash,
            ),
        );
    };
    let n = url_encode(&h.name);
    let line = get::<String>(c, Op::HostPubkey { name: name.into() }).unwrap_or_else(|e| e);
    let spaces: String = if h.spaces.is_empty() {
        t("none. <a href=\"/spaces\">Create one</a>").to_string()
    } else {
        h.spaces
            .iter()
            .map(|s| format!("<a href=\"/space/{}\">{}</a>", url_encode(s), esc(s)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut b = format!(
        "<div class=\"page-head\"><h1><span class=\"dot {}\"></span>{}</h1><div class=\"buttons\">{}</div></div>\
         <p class=\"item-meta\">{}</p><p class=\"{}\">{}</p>",
        if h.blocked { "bad" } else { "ok" },
        esc(&h.name),
        rename_dialog(c, &format!("/host/{n}/rename"), t("Rename machine"), "new", &h.name, "", ""),
        tr!(
            "{login} port {port} · {os} · spaces: {spaces}",
            login = format!("{}@{}", h.user, h.address),
            port = h.port,
            os = h.os,
            html spaces = spaces
        ),
        if h.blocked { "t-bad" } else { "hint" },
        esc(&h.status)
    );
    let install = format!(
        "mkdir -p ~/.ssh && chmod 700 ~/.ssh && echo '{}' >> ~/.ssh/authorized_keys",
        line.replace('\'', "")
    );
    // Windows' OpenSSH reads an administrator's keys from one file of its
    // own, which only Administrators and SYSTEM may change.
    let win_admin = format!(
        "Add-Content -Encoding ascii C:\\ProgramData\\ssh\\administrators_authorized_keys '{}'; \
         icacls.exe C:\\ProgramData\\ssh\\administrators_authorized_keys /inheritance:r /grant \
         '*S-1-5-32-544:F' /grant '*S-1-5-18:F'",
        line.replace('\'', "")
    );
    let win_user = format!(
        "New-Item -Force -ItemType Directory $HOME\\.ssh | Out-Null; Add-Content -Encoding ascii \
         $HOME\\.ssh\\authorized_keys '{}'",
        line.replace('\'', "")
    );
    let others = format!(
        "<details class=\"more\"{}><summary>{}</summary>\
         <p>{}</p><p>{}</p>{}<p class=\"hint\">{}</p><p>{}</p>{}<p class=\"hint\">{}</p>{}\
         <p class=\"hint\">{}</p></details>",
        if h.os == crate::state::Os::Linux { "" } else { " open" },
        t("On macOS or Windows"),
        t("<b>macOS</b>: turn on Remote Login (System Settings → General → Sharing), then add the line as above."),
        t("<b>Windows</b>: first install OpenSSH Server and start it, in PowerShell as administrator (the \
           install can take several minutes; the last part lets only your tailnet reach port 22):"),
        copyable(
            "keywinsshd",
            "Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0; Start-Service sshd; \
             Set-Service sshd -StartupType Automatic; New-NetFirewallRule -Name sshd-tailnet -DisplayName \
             'OpenSSH (tailnet)' -Direction Inbound -Protocol TCP -LocalPort 22 -RemoteAddress 100.64.0.0/10 \
             -Action Allow"
        ),
        t("Where that fails (no Windows Update), install the MSI from \
           <a href=\"https://github.com/PowerShell/Win32-OpenSSH/releases\" target=\"_blank\" \
           rel=\"noopener noreferrer\">Win32-OpenSSH's releases</a> instead."),
        tr!(
            "Then, if {user} is an administrator, its key goes in a file of its own (made when sshd first \
             starts): run this in PowerShell as administrator:",
            user = h.user
        ),
        copyable("keywinadmin", &win_admin),
        tr!("Otherwise, as {user}, in PowerShell:", user = h.user),
        copyable("keywinuser", &win_user),
        tr!(
            "On macOS and Windows its spaces log in as {user}, with all it may do: logins of each space's own \
             are for Linux machines. Check login tells blackthorn which it is (and on Windows, whether commands \
             run in cmd.exe or PowerShell).",
            user = h.user
        ),
    );
    b.push_str(&format!(
        "<section class=\"card\" id=\"key\"><h2>{}</h2><p>{}</p>{}\
         <p class=\"hint\">{}</p>{}{limit}{others}<div class=\"buttons\">{}{}{limit_button}</div></section>",
        t("Key"),
        tr!(
            "blackthorn logs in to {machine} with its own key. Put this line in \
             <code>~{user}/.ssh/authorized_keys</code> there:",
            machine = h.name,
            user = h.user
        ),
        copyable("keyline", &line),
        tr!(
            "Or run this on {machine} as {user}:",
            machine = h.name,
            user = h.user
        ),
        copyable("keycmd", &install),
        button(
            c,
            &format!("/host/{n}/check"),
            t("Check login"),
            "primary",
            ""
        ),
        button(
            c,
            &format!("/host/{n}/rescan"),
            t("Check its host keys again"),
            "",
            ""
        ),
        limit = if h.open_from {
            format!(
                "<p class=\"t-warn\">{}</p>",
                tr!(
                    "This line has no address limit: it works from anywhere. {machine} is on the internet \
                     and the hub reaches it through NAT, so it never sees the hub's own address. Allow SSH to \
                     it only from your own address at its firewall, or put it on your tailnet and move it to \
                     its tailnet address.",
                    machine = h.name
                )
            )
        } else {
            format!(
                "<p class=\"hint\">{}</p>",
                t("The line works only from the hub's own address (<code>from=</code>). A machine on the \
                   internet that the hub reaches through NAT sees another one: put it on your tailnet, or \
                   turn the limit off for it.")
            )
        },
        limit_button = if h.open_from {
            pop_dialog(
                c,
                &format!("/host/{n}/limit-on"),
                t("Limit to the hub's address…"),
                "",
                &trt!("Limit {machine}'s key lines to the hub's address", machine = h.name),
                &format!(
                    "<p class=\"hint\">{}</p>{}",
                    t("Only where the machine sees the hub's own address (on your LAN or tailnet), or \
                       <code>ssh_from</code> says which one it sees; else blackthorn can no longer log in. \
                       Replace the key line on it afterwards."),
                    code_field()
                ),
                t("Limit"),
            )
        } else {
            pop_dialog(
                c,
                &format!("/host/{n}/limit-off"),
                t("Remove the address limit…"),
                "",
                &trt!("Key lines for {machine} without an address limit", machine = h.name),
                &format!(
                    "<p class=\"hint\">{}</p>{}",
                    t("Its key lines then work from anywhere: a space's agent that copied its key out could \
                       log in from elsewhere, past the hub's blocks. Allow SSH to the machine only from your \
                       own address at its firewall, if you can (on DigitalOcean, a Cloud Firewall). Replace \
                       the key line on it afterwards."),
                    code_field()
                ),
                t("Remove the limit"),
            )
        },
    ));
    b.push_str(&logins_card(c, h));
    b.push_str("<section class=\"row\">");
    b.push_str(&format!(
        "<section class=\"card\"><h2>{}</h2><p>{}</p><form method=\"post\" action=\"/host/{n}/move-scan\" class=\"stack\">{}\
         <div class=\"fields\"><label>{} <input name=\"target\" value=\"{}\" required></label>\
         <label class=\"narrow\">{} <input name=\"port\" value=\"{}\" inputmode=\"numeric\"></label></div>\
         <div><button>{}</button></div></form></section>",
        t("Address"),
        tr!(
            "Moved {name} to another network, such as its tailnet address? Its spaces stay. blackthorn first \
             checks that the machine at the new address is {name}: it must show the host keys recorded for it.",
            name = h.name
        ),
        csrf(c),
        t("Login"),
        esc(&format!("{}@{}", h.user, h.address)),
        t("Port"),
        h.port,
        t("Next: check it is the right machine"),
    ));
    if h.blocked {
        b.push_str(&format!(
            "<section class=\"card attention\"><h2>{}</h2><p>{}</p>{}</section>",
            t("Blocked"),
            if h.status.contains(" for ") {
                tr!(
                    "No space can reach {machine} until you unblock it or the time runs out.",
                    machine = h.name
                )
            } else {
                tr!(
                    "No space can reach {machine} until you unblock it.",
                    machine = h.name
                )
            },
            button(
                c,
                &format!("/host/{n}/unblock"),
                t("Unblock now"),
                "primary",
                ""
            )
        ));
    } else {
        b.push_str(&format!(
            "<section class=\"card\"><h2>{block}</h2><p>{}</p><form method=\"post\" action=\"/host/{n}/block\" class=\"stack\">{}<div class=\"fields\">{}<label>{} \
             <input name=\"reason\" placeholder=\"{}\"></label></div><div><button class=\"danger\">{block}</button></div></form></section>",
            tr!(
                "Cut every space off from {machine} now, including open connections.",
                machine = h.name
            ),
            csrf(c),
            duration_select(&["15m", "1h", "4h", "1d"], "1h", true).replace("value=\"forever\"", "value=\"\""),
            t("Reason"),
            t("optional"),
            block = t("Block"),
        ));
    }
    b.push_str(&format!(
        "<section class=\"card danger\"><h2>{}</h2><p>{}</p>\
         <form method=\"post\" action=\"/host/{n}/rm\" class=\"stack\" data-confirm=\"{}\">{}{}\
         <button class=\"danger\">{}</button></form></section></section>",
        t("Remove"),
        tr!(
            "Forget {machine} and delete its key. Delete its spaces first.",
            machine = h.name
        ),
        tr!("Remove machine {machine}?", machine = h.name),
        csrf(c),
        code_field(),
        t("Remove machine"),
    ));
    Reply::Html(200, page(c, &h.name, &b, flash))
}

/// The logins of the machine's spaces, and setting the machine up for
/// logins of each space's own.
/// Certificates on a set-up machine: whether it takes them, and removing
/// blackthorn's key line once it does.
fn ca_html(c: &Ctx, h: &HostView) -> String {
    if !h.ca {
        return format!(
            "<p class=\"hint\">{}</p>",
            match &h.ca_problem {
                Some(p) => tr!(
                    "SSH certificates: not here ({problem}). The spaces log in with keys of their own.",
                    problem = p
                ),
                None => t("SSH certificates: not here. The spaces log in with keys of their own.").to_string(),
            }
        );
    }
    let key = if h.key_dropped {
        t("Only certificates open it: blackthorn's key line is gone.").to_string()
    } else {
        format!(
            "{}<form method=\"post\" action=\"/host/{}/drop-key\" class=\"stack\">{}{}\
             <div><button>{}</button></div></form>",
            tr!(
                "blackthorn's own key line is still in <b>{user}</b>'s <code>authorized_keys</code>. Once you \
                 remove it, only certificates, good for minutes, open this machine, and nothing kept on the hub \
                 does by itself.",
                user = h.user
            ),
            url_encode(&h.name),
            csrf(c),
            code_field(),
            t("Remove the key line"),
        )
    };
    format!(
        "<p>{} {key}</p>",
        t("SSH certificates: <span class=\"badge ok\">yes</span>. The spaces log in with a key that exists \
           only in memory and a certificate good for ten minutes (<a href=\"/settings#ca\">Settings</a>).")
    )
}

fn logins_card(c: &Ctx, h: &HostView) -> String {
    let n = url_encode(&h.name);
    let setup_dialog = |label: &str, class: &str| {
        pop_dialog(
            c,
            &format!("/host/{n}/setup"),
            label,
            class,
            t("Logins of each space's own"),
            &format!(
                "<p class=\"hint\">{}</p>{}",
                tr!(
                    "blackthorn logs in to {machine} as <b>{user}</b> (root, or sudo without a password) and: \
                     installs sudo if missing, has sshd read the spaces' key lines from \
                     <code>/etc/ssh/blackthorn</code> (only root writes there), installs the logger that records \
                     every command where only root reads it, and checks for rootless Docker. Then it makes each \
                     space's logins. Linux only. Or run it yourself as root there: \
                     <code>sudo thorn host setup {machine} --print</code>.",
                    machine = h.name,
                    user = h.user
                ),
                code_field()
            ),
            t("Set up"),
        )
    };
    let mut b = String::new();
    if h.os != crate::state::Os::Linux && h.setup.is_none() {
        b.push_str(&format!(
            "<p>{}</p><p class=\"hint\">{}</p>",
            tr!(
                "{machine} runs {os}: its spaces log in as <b>{user}</b>, the login blackthorn was given, with all \
                 it may do (its files, its keys, sudo if it may use it without a password). Logins of each space's \
                 own (read-only, user, root for a time) are for Linux machines.",
                machine = h.name,
                os = h.os,
                user = h.user
            ),
            t("A login made for blackthorn alone, with only what its spaces need, keeps the rest of the machine \
               out of their reach."),
        ));
        return format!(
            "<section class=\"card\" id=\"logins\"><h2>{}</h2>{b}</section>",
            t("Logins")
        );
    }
    match h.setup {
        Some(at) => {
            b.push_str(&format!(
                "<p>{}</p><p class=\"hint\">{}</p>",
                tr!(
                    "Each space has logins of its own here: <b>bt-&lt;id&gt;</b>, an ordinary user with \
                     <code>/srv/&lt;space&gt;</code> and its own containers (root, when given, through sudo), and \
                     <b>bt-&lt;id&gt;-ro</b>, which reads logs and container status. blackthorn itself logs in as \
                     <b>{user}</b>; no space gets that login.",
                    user = h.user
                ),
                tr!(
                    "Set up {when}. Rootless Docker: {docker}. Every command the spaces run here is recorded in \
                     <code>/var/log/blackthorn/commands.log</code>, which only root reads.",
                    html when = when_utc(at),
                    docker = if h.rootless_docker {
                        t("yes")
                    } else {
                        t("no (only Debian and Ubuntu with Docker's packages for now)")
                    }
                )
            ));
            b.push_str(&ca_html(c, h));
            if !h.logins.is_empty() {
                let rows: String = h
                    .logins
                    .iter()
                    .map(|(sp, user, tier)| {
                        format!(
                            "<li><a href=\"/space/{}\">{}</a>: {} <span class=\"badge {}\">{}</span></li>",
                            url_encode(sp),
                            esc(sp),
                            esc(user),
                            match tier {
                                crate::state::Tier::ReadOnly => "ro",
                                crate::state::Tier::User => "user",
                                crate::state::Tier::Root => "admin",
                            },
                            esc(&tier_word(&tier.to_string()))
                        )
                    })
                    .collect();
                b.push_str(&format!("<ul class=\"plain\">{rows}</ul>"));
            }
            b.push_str(&setup_dialog(t("Set it up again…"), ""));
        }
        None if h.user == "root" => {
            b.push_str(&format!(
                "<p>{}</p><p class=\"hint\">{}</p>",
                t("blackthorn logs in as <b>root</b>, and its spaces do too: they have root or nothing. Set it up \
                   for logins of each space's own: each gets an ordinary user login and a read-only one, and root \
                   only for a time you choose."),
                if h.readonly.is_some() {
                    t("blackthorn tries this by itself every hour. Its shared read-only login of before goes once \
                       each space has its own.")
                } else {
                    t("blackthorn tries this by itself every hour.")
                }
            ));
            b.push_str(&setup_dialog(t("Set up…"), "primary"));
        }
        None => {
            b.push_str(&format!(
                "<p>{}</p><p class=\"hint\">{}</p>",
                tr!(
                    "blackthorn logs in as <b>{user}</b>, and its spaces do too: they can read and change \
                     everything that login can, its SSH keys too, and get no root. A login made for blackthorn \
                     alone is safer.",
                    user = h.user
                ),
                tr!(
                    "If {user} can use sudo without a password, set it up for logins of each space's own here. If \
                     not, run <code>sudo thorn host setup {machine} --print</code> on the hub, run what it prints \
                     as root on {machine} (it also lets blackthorn's key log in as root), then \
                     <code>sudo thorn host setup {machine} --verify</code>.",
                    user = h.user,
                    machine = h.name
                )
            ));
            b.push_str(&setup_dialog(t("Set up…"), ""));
        }
    }
    if let Some(p) = &h.clock {
        b.push_str(&format!("<p class=\"t-bad\">{}</p>", esc(&capital(p))));
    }
    if let Some(p) = &h.problem {
        b.push_str(&format!(
            "<p class=\"t-bad\">{}</p>",
            tr!("Setting it up failed: {problem}", problem = p)
        ));
    }
    if !h.pending.is_empty() {
        b.push_str(&format!(
            "<p class=\"t-bad\">{}</p>",
            tr!(
                "Still to do here, once it can be reached (tried every minute): {work}.",
                work = h.pending.join("; ")
            )
        ));
    }
    format!(
        "<section class=\"card\" id=\"logins\"><h2>{}</h2>{b}</section>",
        t("Logins")
    )
}

fn host_post(c: &Ctx, name: &str, action: &str, form: &HashMap<String, String>) -> Reply {
    let here = format!("/host/{}", url_encode(name));
    match action {
        "setup" | "readonly" => back(
            &here,
            get::<crate::logins::SetupDone>(
                c,
                Op::HostSetup {
                    name: name.into(),
                    code: f(form, "code").into(),
                },
            )
            .map(|d| {
                let mut m = trt!("{machine} is set up for logins of each space's own", machine = name);
                if !d.report.is_empty() {
                    m.push_str(&format!(" ({})", d.report.join("; ")));
                }
                if !d.waiting.is_empty() {
                    m.push_str(&trt!(
                        ". Not made yet for: {spaces} (tried again every minute)",
                        spaces = d.waiting.join(", ")
                    ));
                }
                m
            }),
        ),
        "limit-on" | "limit-off" => back(
            &format!("{here}#key"),
            get::<String>(
                c,
                Op::HostOpenFrom {
                    name: name.into(),
                    open: action == "limit-off",
                    code: f(form, "code").into(),
                },
            ),
        ),
        "drop-key" => back(
            &here,
            get::<serde_json::Value>(
                c,
                Op::HostDropKey {
                    name: name.into(),
                    code: f(form, "code").into(),
                },
            )
            .map(|_| trt!("{machine} now takes only certificates from blackthorn", machine = name)),
        ),
        "check" => back(
            &here,
            get::<String>(c, Op::HostCheck { name: name.into() })
                .map(|os| trt!("blackthorn can log in to {machine} ({os})", machine = name, os = os)),
        ),
        "block" => back(
            &here,
            get::<Option<u64>>(
                c,
                Op::HostBlock {
                    name: name.into(),
                    duration: opt(form, "duration"),
                    reason: opt(form, "reason"),
                },
            )
            .map(|u| match u {
                Some(u) => trt!("blocked until {when} UTC", when = crate::ops::rfc3339(u)),
                None => t("blocked until you unblock it").into(),
            }),
        ),
        "unblock" => back(
            &here,
            get::<serde_json::Value>(c, Op::HostUnblock { name: name.into() })
                .map(|_| t("unblocked").into()),
        ),
        "rescan" => match get::<(Scan, bool)>(c, Op::HostRescan { name: name.into() }) {
            Ok((_, false)) => back(&here, Ok(t("host keys unchanged").into())),
            Ok((scan, true)) => {
                let b = format!(
                    "<p class=\"flash err\">{}</p>{}",
                    tr!(
                        "{machine}'s host keys changed. If you did not reinstall it or regenerate its keys, stop here.",
                        machine = name
                    ),
                    keys_confirm(
                        c,
                        name,
                        &scan,
                        &format!("{here}/rescan-confirm"),
                        "",
                        t("save the new keys"),
                        &here
                    )
                );
                Reply::Html(200, page(c, t("Host keys changed"), &b, &Flash::default()))
            }
            Err(e) => back(&here, Err(e)),
        },
        "rescan-confirm" => back(
            &here,
            get::<serde_json::Value>(
                c,
                Op::HostRescanConfirm {
                    name: name.into(),
                    keys: serde_json::from_str(f(form, "keys")).unwrap_or_default(),
                    code: f(form, "code").into(),
                },
            )
            .map(|_| t("new host keys saved").into()),
        ),
        "move-scan" => {
            let target = f(form, "target").trim().to_string();
            let port: u16 = f(form, "port").trim().parse().unwrap_or(22);
            match get::<Scan>(
                c,
                Op::HostMoveScan {
                    name: name.into(),
                    target: target.clone(),
                    port,
                },
            ) {
                Ok(scan) => {
                    let hidden = format!(
                        "<input type=\"hidden\" name=\"target\" value=\"{}\">\
                         <input type=\"hidden\" name=\"port\" value=\"{port}\">",
                        esc(&target)
                    );
                    let b = keys_confirm(
                        c,
                        name,
                        &scan,
                        &format!("{here}/move"),
                        &hidden,
                        &trt!("move {name}", name = name),
                        &here,
                    );
                    Reply::Html(200, page(c, t("Check the machine"), &b, &Flash::default()))
                }
                Err(e) => back(&here, Err(e)),
            }
        }
        "move" => back(
            &here,
            get::<String>(
                c,
                Op::HostMove {
                    name: name.into(),
                    target: f(form, "target").into(),
                    port: f(form, "port").parse().unwrap_or(22),
                    keys: serde_json::from_str(f(form, "keys")).unwrap_or_default(),
                    new_keys: f(form, "new_keys") == "1",
                    code: f(form, "code").into(),
                },
            )
            .map(|_| {
                t("moved; replace its key line on the machine with the one below, then press Check").into()
            }),
        ),
        "rename" => {
            let new = f(form, "new").trim().to_string();
            match get::<serde_json::Value>(
                c,
                Op::HostRename {
                    old: name.into(),
                    new: new.clone(),
                    code: f(form, "code").into(),
                },
            ) {
                Ok(_) => back(
                    &format!("/host/{}", url_encode(&new)),
                    Ok(trt!("renamed; its spaces now reach it as ssh {name}", name = new)),
                ),
                Err(e) => back(&here, Err(e)),
            }
        }
        "rm" => match get::<serde_json::Value>(
            c,
            Op::HostRm {
                name: name.into(),
                code: f(form, "code").into(),
            },
        ) {
            Ok(_) => back(
                "/hosts",
                Ok(trt!(
                    "removed {machine}; delete its key line from its authorized_keys",
                    machine = name
                )),
            ),
            Err(e) => back(&here, Err(e)),
        },
        _ => back(&here, Err(t("unknown action").into())),
    }
}

/// Which settings are lists of addresses, and of what kind.
fn list_kind(key: &str) -> Option<&'static str> {
    match key {
        "inbound.admin_from" | "never_manage" | "inbound.deny_from" | "ssh_from" => Some("ip"),
        "web.listen" => Some("socket"),
        _ => None,
    }
}

fn update_card(c: &Ctx) -> String {
    let u = match get::<ops::UpdateInfo>(c, Op::UpdateCheck { refresh: false }) {
        Ok(u) => u,
        Err(e) => ops::UpdateInfo {
            current: VERSION.into(),
            error: Some(e),
            ..Default::default()
        },
    };
    let check_again = button(c, "/update/check", t("Check again"), "link", "");
    let body = if u.running {
        format!(
            "<p>{}</p>",
            t("An update is running right now; this page comes back in a minute.")
        )
    } else if let Some(e) = &u.error {
        format!(
            "<p>{} {check_again}</p>",
            tr!(
                "This hub runs <b>v{version}</b>. Could not check for a newer release: {error}",
                version = u.current,
                error = e
            )
        )
    } else if u.newer {
        format!(
            "<p>{} <a href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">{}</a></p>\
             <p class=\"hint\">{}</p>\
             <form method=\"post\" action=\"/update\" class=\"stack\">{}{}<div><button class=\"primary\">{}</button></div></form>",
            tr!(
                "This hub runs <b>v{version}</b>; <b>{latest}</b> is out.",
                version = u.current,
                latest = u.latest.as_deref().unwrap_or("")
            ),
            esc(u.url.as_deref().unwrap_or(ops::RELEASES)),
            t("What is new"),
            t("Updating downloads the release's installer from GitHub, checks the new <code>thorn</code> \
               against the release's checksums, and restarts the web UI. Settings, accounts and spaces stay; \
               running chats are not interrupted."),
            csrf(c),
            code_field(),
            tr!("Update to {latest}", latest = u.latest.as_deref().unwrap_or("")),
        )
    } else {
        format!(
            "<p>{} {check_again}</p>",
            tr!(
                "This hub runs <b>v{version}</b>, the latest release.",
                version = u.current
            )
        )
    };
    format!(
        "<section class=\"card\" id=\"update\"><h2>{}</h2>{body}</section>",
        t("blackthorn version")
    )
}

/// The pages' language: this account's choice, and on Settings the hub's
/// default too (`web.language`, for the login page and accounts that chose
/// none).
fn language_card(c: &Ctx, settings: bool) -> String {
    let select = |name: &str, current: &str, auto: &'static str| -> String {
        let opts: String = std::iter::once((crate::i18n::AUTO, auto))
            .chain(crate::i18n::LANGS.iter().copied())
            .map(|(code, label)| {
                format!(
                    "<option value=\"{code}\"{}{}>{}</option>",
                    if code == crate::i18n::AUTO {
                        String::new()
                    } else {
                        format!(" lang=\"{code}\"")
                    },
                    if code == current { " selected" } else { "" },
                    esc(label)
                )
            })
            .collect();
        format!("<select name=\"{name}\">{opts}</select>")
    };
    let back_to = if settings {
        "/settings#language"
    } else {
        "/account#language"
    };
    let mine = format!(
        "<form method=\"post\" action=\"/account/language\" class=\"stack\">{}\
         <input type=\"hidden\" name=\"back\" value=\"{back_to}\"><label>{} {}</label>\
         <div><button class=\"primary\">{}</button></div></form>",
        csrf(c),
        t("Your language"),
        select(
            "lang",
            &c.lang,
            t("Automatic: the hub's default, else your browser's language")
        ),
        t("Save"),
    );
    let hub = if settings && c.admin {
        format!(
            "<form method=\"post\" action=\"/settings\" class=\"stack\">{}<label>{} {}</label>\
             <p class=\"hint\">{}</p>{}<div><button>{}</button></div></form>",
            csrf(c),
            t("The hub's default"),
            select(
                "web.language",
                &hub_lang(),
                t("Automatic: each browser's language")
            ),
            t("For the login page, and for accounts that chose no language of their own."),
            code_field(),
            t("Save"),
        )
    } else {
        String::new()
    };
    format!(
        "<section class=\"card\" id=\"language\"><h2>{}</h2><p class=\"hint\">{}</p>{mine}{hub}</section>",
        t("Language"),
        t("The language of these pages. Chats, terminals, code and what the agents write stay as they are."),
    )
}

fn settings_page(c: &Ctx, flash: &Flash) -> Reply {
    let settings = match get::<Vec<Setting>>(c, Op::ConfigShow) {
        Ok(s) => s,
        Err(e) => {
            return Reply::Html(
                500,
                page(c, t("Settings"), &format!("<pre>{}</pre>", esc(&e)), flash),
            )
        }
    };
    let peers = get::<Vec<Peer>>(c, Op::TailnetPeers).unwrap_or_default();
    let mut fields = String::new();
    // The language has a card of its own.
    for s in settings.iter().filter(|s| s.key != "web.language") {
        let key = esc(&s.key);
        let input = match list_kind(&s.key) {
            _ if matches!(s.key.as_str(), "egress.https_anywhere" | "web.idle_logout") => {
                let on = s.value == "true";
                format!(
                    "<select name=\"{key}\" id=\"{key}\"><option value=\"true\"{}>true</option><option value=\"false\"{}>false</option></select>",
                    if on { " selected" } else { "" },
                    if on { "" } else { " selected" },
                )
            }
            Some(kind) => format!(
                "<div class=\"list-edit\" data-kind=\"{kind}\"><input name=\"{key}\" id=\"{key}\" value=\"{}\" \
                 placeholder=\"{}\" class=\"list-raw\" autocomplete=\"off\"></div>",
                esc(&s.value),
                t("(empty)")
            ),
            None => format!(
                "<input name=\"{key}\" id=\"{key}\" value=\"{}\" placeholder=\"{}\">",
                esc(&s.value),
                t("(empty)")
            ),
        };
        fields.push_str(&format!(
            "<div class=\"setting\"><label for=\"{key}\"><code>{key}</code></label><p class=\"hint\">{}</p>{input}</div>",
            esc(&crate::i18n::t_dyn(&s.help))
        ));
    }
    let you = c
        .client
        .map(|a| {
            format!(
                " {}",
                tr!(
                    "You are connected from <code>{address}</code>.",
                    address = a
                )
            )
        })
        .unwrap_or_default();
    // What the address picker offers: this device, then the tailnet's.
    let picker = serde_json::json!({
        "you": c.client.map(|a| a.to_string()),
        "peers": peers,
    });
    let peers_note = if peers.is_empty() {
        format!(
            "<p class=\"hint\">{}</p>",
            t("This hub is not on a tailnet (or <code>tailscale</code> is not installed), so the address picker \
               offers only the device you are on.")
        )
    } else {
        format!(
            "<p class=\"hint\">{}</p>",
            tr!(
                "The address picker lists the {n} devices on this hub's tailnet, and whether they are online.",
                n = peers.len()
            )
        )
    };
    let ts = get::<ops::TailscaleView>(c, Op::TailscaleShow).unwrap_or_default();
    let codex = get::<ops::CodexView>(c, Op::CodexShow).unwrap_or_default();
    let claude = get::<ops::CodexView>(c, Op::ClaudeShow).unwrap_or_default();
    let agy = get::<ops::CodexView>(c, Op::AntigravityShow).unwrap_or_default();
    let ca = ca_card(c);
    let secrets = all_secrets_card(c);
    let b = format!(
        "<h1>{}</h1>{}{}{}{}{}{}{}{ca}{secrets}<section class=\"card\"><h2>{}</h2><p class=\"hint\">{}{you} {}</p>\
         {peers_note}<form method=\"post\" action=\"/settings\" class=\"stack settings\">{}{fields}{}\
         <div><button class=\"primary\">{}</button></div></form></section>\
         <dialog id=\"add-address\" data-picker=\"{}\"><form method=\"dialog\" class=\"stack\">\
         <h2>{}</h2><label>{} <input name=\"address\" autocomplete=\"off\" spellcheck=\"false\"></label>\
         <p class=\"dialog-error t-bad\" hidden></p><div class=\"suggest\"></div>\
         <div class=\"buttons\"><button value=\"add\" class=\"primary\">{}</button><button value=\"cancel\" formnovalidate>{}</button></div>\
         </form></dialog>\
         <section class=\"card\" id=\"backup\"><h2>{}</h2><p>{}</p><p class=\"hint\">{}</p></section>",
        t("Settings"),
        language_card(c, true),
        update_card(c),
        claude_card(c, &claude),
        codex_card(c, &codex),
        antigravity_card(c, &agy),
        tailscale_card(c, &ts),
        notify_card(c),
        t("Network and access"),
        t("Saved to <code>/etc/blackthorn/config.toml</code> and applied at once."),
        t("A change that would shut you out is refused."),
        csrf(c),
        code_field(),
        t("Save"),
        esc(&picker.to_string()),
        t("Add an address"),
        t("Address"),
        t("Add"),
        t("Cancel"),
        t("Backup"),
        tr!(
            "On the hub: <code>sudo thorn export FILE</code> saves everything blackthorn keeps (settings, machine \
             keys, accounts, spaces with their Claude logins and chats, what they ran) to one file; \
             <code>sudo thorn import FILE</code> brings it back, on this hub or a new one, with this version \
             of blackthorn ({version}) or a later one.",
            version = crate::backup::version()
        ),
        t("Only from the hub's own terminal: the file holds every secret here."),
    );
    // Watched while an install or sign-in runs.
    let head = if claude.running {
        "<meta http-equiv=\"refresh\" content=\"5;url=/settings#claude\">"
    } else if codex.running {
        "<meta http-equiv=\"refresh\" content=\"5;url=/settings#codex\">"
    } else if agy.running {
        "<meta http-equiv=\"refresh\" content=\"5;url=/settings#antigravity\">"
    } else if ts.busy.is_some() {
        "<meta http-equiv=\"refresh\" content=\"5;url=/settings#tailscale\">"
    } else {
        ""
    };
    Reply::Html(200, page_with(c, t("Settings"), &b, flash, head))
}

/// Every secret on the hub: what to replace, and where, after a break-in.
fn all_secrets_card(c: &Ctx) -> String {
    let list = get::<Vec<crate::secrets::View>>(c, Op::SecretAll).unwrap_or_default();
    let rows: String = list
        .iter()
        .map(|v| {
            format!(
                "<tr><td><a href=\"/space/{}#secrets\">{}</a></td><td><code>{}</code>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                url_encode(&v.space),
                esc(&v.space),
                esc(&v.meta.name),
                if v.meta.leaked.is_some() {
                    format!(" <span class=\"badge bad\">{}</span>", t("seen in a chat"))
                } else if v.due {
                    format!(" <span class=\"badge warn\">{}</span>", t("due"))
                } else {
                    String::new()
                },
                esc(&v.meta.hosts.join(", ")),
                when_utc(v.meta.set_at),
                if v.meta.url.is_empty() {
                    "-".to_string()
                } else {
                    format!(
                        "<a href=\"{0}\" rel=\"noreferrer noopener\" target=\"_blank\">{0}</a>",
                        esc(&v.meta.url)
                    )
                }
            )
        })
        .collect();
    let body = if rows.is_empty() {
        format!(
            "<p>{}</p>",
            t("No secrets yet. Set them on a space's page.")
        )
    } else {
        format!(
            "<div class=\"table-wrap\"><table><thead><tr><th>{}</th><th>{}</th><th>{}</th><th>{}</th>\
             <th>{}</th></tr></thead><tbody>{rows}</tbody></table></div>",
            t("Space"),
            t("Secret"),
            t("Machines"),
            t("Set"),
            t("Make a new one"),
        )
    };
    format!(
        "<section class=\"card\" id=\"secrets\"><h2>{}</h2><p class=\"hint\">{}</p>{body}</section>",
        t("Secrets"),
        tr!(
            "Every secret the hub keeps, sealed with its key in <code>{file}</code> (root's). If the hub was broken \
             into, replace each of them, starting with those that can do the most.",
            file = crate::secrets::MASTER
        )
    )
}

/// SSH certificates: the hub CA, the recovery key, the machines.
fn ca_card(c: &Ctx) -> String {
    let st = match get::<crate::ca::Status>(c, Op::CaShow) {
        Ok(s) => s,
        Err(e) => {
            return format!(
                "<section class=\"card\" id=\"ca\"><h2>{}</h2><p class=\"t-bad\">{}</p></section>",
                t("SSH certificates"),
                esc(&e)
            )
        }
    };
    let machines = if st.trusting.is_empty() && st.not.is_empty() {
        format!("<p>{}</p>", t("No machine is set up yet."))
    } else {
        let mut m = String::new();
        if !st.trusting.is_empty() {
            m.push_str(&format!(
                "<p>{}</p>",
                tr!("Trusted by {machines}.", machines = st.trusting.join(", "))
            ));
        }
        for (n, why) in &st.not {
            m.push_str(&format!(
                "<p class=\"hint\">{}</p>",
                tr!(
                    "Not on <a href=\"{url}\">{machine}</a>: {why}.",
                    url = format!("/host/{}", url_encode(n)),
                    machine = n,
                    why = why
                )
            ));
        }
        m
    };
    let recovery = match &st.recovery {
        Some(fp) => format!(
            "<p>{}</p>\
             <form method=\"post\" action=\"/ca/recovery\" class=\"stack\">{}<input type=\"hidden\" name=\"replace\" value=\"1\">{}\
             <div><button>{}</button></div></form>",
            tr!(
                "Recovery key: <code>{fingerprint}</code>. Keep it away from this hub. Making a new one retires it.",
                fingerprint = fp
            ),
            csrf(c),
            code_field(),
            t("Make a new recovery key"),
        ),
        None => format!(
            "<p class=\"t-warn\">{}</p>\
             <form method=\"post\" action=\"/ca/recovery\" class=\"stack\">{}{}\
             <div><button class=\"primary\">{}</button></div></form>",
            t("No recovery key yet. Without one, a hub that was broken into can only be replaced by setting up \
               each machine again by hand."),
            csrf(c),
            code_field(),
            t("Make the recovery key"),
        ),
    };
    let latest = if st.latest.is_empty() {
        String::new()
    } else {
        format!(
            "<details><summary>{}</summary><pre>{}</pre></details>",
            t("Latest certificates"),
            esc(&st.latest.join("\n"))
        )
    };
    format!(
        "<section class=\"card\" id=\"ca\"><h2>{}</h2><p class=\"hint\">{}</p><p>{}</p>{machines}{recovery}{latest}</section>",
        t("SSH certificates"),
        tr!(
            "Set-up machines trust blackthorn's certificate authority instead of each of its keys. A space's key \
             exists only in memory, with a certificate good for ten minutes, renewed while it may work there; each \
             certificate's serial is in the machine's sshd log and in <code>{file}</code>.",
            file = crate::ca::CERT_LOG
        ),
        tr!("Hub CA: <code>{key}</code>", key = st.hub),
    )
}

/// An agent's install card body: its version, a running or failed install,
/// and the button to install or update it.
fn install_state(
    c: &Ctx,
    v: &ops::CodexView,
    what: &str,
    action: &str,
    unit: &str,
    none: &str,
) -> String {
    if v.running {
        return format!(
            "<p>{}</p>",
            tr!(
                "Installing {what} right now; this page refreshes until it is done.",
                what = what
            )
        );
    }
    let now = match &v.version {
        Some(ver) => format!(
            "<p>{}</p>",
            tr!("Installed: <b>{version}</b>.", version = ver)
        ),
        None => format!("<p>{} {none}</p>", t("Not installed.")),
    };
    let failed = if v.failed {
        format!(
            "<p class=\"t-bad\">{}</p>",
            tr!(
                "The last install failed; see <code>journalctl -u {unit}</code> on the hub.",
                unit = unit
            )
        )
    } else {
        String::new()
    };
    format!(
        "{now}{failed}<form method=\"post\" action=\"{action}\" class=\"stack\">{}{}<div><button{}>{}</button></div></form>",
        csrf(c),
        code_field(),
        if v.version.is_none() { " class=\"primary\"" } else { "" },
        if v.version.is_some() {
            tr!("Update {what}", what = what)
        } else {
            tr!("Install {what}", what = what)
        },
    )
}

/// Anthropic's Claude Code on the hub: installed, which version; install
/// or update.
fn claude_card(c: &Ctx, v: &ops::CodexView) -> String {
    let state = install_state(
        c,
        v,
        "Claude Code",
        "/claude/install",
        ops::CLAUDE_UNIT,
        t("Spaces can run Claude once it is."),
    );
    format!(
        "<section class=\"card\" id=\"claude\"><h2>Claude Code</h2><p class=\"hint\">{}</p>{state}</section>",
        t("Anthropic's coding agent, what spaces run unless they run Codex. It is installed with Anthropic's own \
           installer, then copied to <code>/usr/local/bin/claude</code>, where spaces can run it but not change it; \
           new Claude sessions use a new version, running ones once their space restarts. Each Claude space signs \
           in on its own.")
    )
}

/// Google's Antigravity CLI on the hub: installed, which version; install
/// or update.
fn antigravity_card(c: &Ctx, v: &ops::CodexView) -> String {
    let state = install_state(
        c,
        v,
        "Antigravity",
        "/antigravity/install",
        ops::ANTIGRAVITY_UNIT,
        t("Spaces can run Antigravity once it is."),
    );
    format!(
        "<section class=\"card\" id=\"antigravity\"><h2>Antigravity</h2><p class=\"hint\">{}</p>{state}</section>",
        t("Google's coding agent (the Antigravity CLI, <code>agy</code>; it replaces Gemini CLI, which Google no \
           longer serves to personal accounts). It runs behind the hub's bridge (the Agent Client Protocol), so its \
           chats are on this web page. Installing it fetches Google's build, checked against the SHA-512 Google \
           lists, into <code>/opt/antigravity</code>, where spaces can run it but not change it; spaces use a new \
           version once restarted. Each Antigravity space signs in on its own, with a Google account or a Gemini \
           API key.")
    )
}

/// OpenAI's Codex on the hub: installed, which version; install or update.
fn codex_card(c: &Ctx, v: &ops::CodexView) -> String {
    let state = install_state(
        c,
        v,
        "Codex",
        "/codex/install",
        ops::CODEX_UNIT,
        t("Spaces can run Codex once it is."),
    );
    format!(
        "<section class=\"card\" id=\"codex\"><h2>Codex</h2><p class=\"hint\">{}</p>{state}</section>",
        t("OpenAI's coding agent, for spaces that run it instead of Claude Code. It is installed with OpenAI's \
           own installer into <code>/opt/codex</code>, where spaces can run it but not change it; spaces use a new \
           version once restarted. Each Codex space signs in on its own, with a ChatGPT account or an OpenAI API key.")
    )
}

fn tailscale_card(c: &Ctx, v: &ops::TailscaleView) -> String {
    let link = |url: &str, text: &str| {
        format!(
            "<a href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">{}</a>",
            esc(url),
            esc(text)
        )
    };
    let action = |path: &str, label: &str, title: &str, hint: &str| {
        pop_dialog(
            c,
            &format!("/tailscale/{path}"),
            label,
            "primary",
            title,
            &format!("<p class=\"hint\">{hint}</p>{}", code_field()),
            label,
        )
    };
    let mut body = String::new();
    if let Some(b) = &v.busy {
        body.push_str(&format!(
            "<p><span class=\"badge\">{}</span> {}</p>",
            esc(b),
            t("This page refreshes by itself.")
        ));
    }
    if !v.installed {
        body.push_str(&format!(
            "<p>{}</p>",
            t("Tailscale is not installed on this hub.")
        ));
        if v.busy.is_none() {
            body.push_str(&action(
                "install",
                t("Install Tailscale"),
                t("Install Tailscale"),
                t("Runs Tailscale's own installer (https://tailscale.com/install.sh), which adds its package \
                   repository for this system and installs it. Then sign in."),
            ));
        }
    } else {
        let state = match v.state.as_str() {
            "Running" => format!("<span class=\"t-ok\">{}</span>", t("on the tailnet")),
            "NeedsLogin" => format!("<span class=\"t-bad\">{}</span>", t("needs to sign in")),
            "NeedsMachineAuth" => format!(
                "<span class=\"t-bad\">{}</span>",
                t("waiting for an admin to approve it")
            ),
            "Stopped" => format!("<span class=\"t-bad\">{}</span>", t("stopped")),
            "" => format!(
                "<span class=\"t-bad\">{}</span>",
                t("not answering (is tailscaled running?)")
            ),
            s => esc(s),
        };
        let mut rows = vec![
            (t("Version"), esc(v.version.as_deref().unwrap_or("?"))),
            (t("State"), state),
        ];
        if let Some(n) = &v.name {
            rows.push((t("Name"), format!("<code>{}</code>", esc(n))));
        }
        if !v.ips.is_empty() {
            let ips: Vec<String> = v.ips.iter().map(|a| format!("<code>{a}</code>")).collect();
            rows.push((t("Addresses"), ips.join(" ")));
        }
        if let Some(tailnet) = &v.tailnet {
            rows.push((
                t("Tailnet"),
                tr!(
                    "{tailnet} · coordinated by {control}",
                    tailnet = tailnet,
                    control = v.control.as_deref().unwrap_or("?")
                ),
            ));
        }
        if v.state == "Running" {
            rows.push((
                t("Devices"),
                tr!("{n} ({online} online)", n = v.peers, online = v.online),
            ));
        }
        body.push_str("<dl class=\"facts\">");
        for (k, val) in rows {
            body.push_str(&format!("<dt>{k}</dt><dd>{val}</dd>"));
        }
        body.push_str("</dl>");
        if let Some(u) = &v.auth_url {
            body.push_str(&format!(
                "<p>{}</p>",
                tr!(
                    "Sign the hub in: {link} (log in with your Tailscale account; this page shows it once it is done).",
                    html link = link(u, t("open the sign-in page"))
                )
            ));
        } else if v.state != "Running" && v.busy.is_none() {
            body.push_str(&action(
                "up",
                t("Sign in to Tailscale"),
                t("Sign the hub in to Tailscale"),
                t("Joins the hub to your tailnet on Tailscale's own coordination server: a sign-in link shows \
                   here. The hub keeps its own DNS settings."),
            ));
        }
        if v.state == "Running" {
            let mut links = Vec::new();
            match v.web_url() {
                Some(u) => {
                    links.push(link(&u, t("Tailscale's web interface")));
                    body.push_str(&format!(
                        "<p>{}</p>",
                        t("Tailscale's web interface is on, for the devices allowed to manage the hub \
                           (<code>inbound.admin_from</code>).")
                    ));
                    body.push_str(&action(
                        "web-off",
                        t("Turn it off"),
                        t("Turn off Tailscale's web interface"),
                        t("Port 5252 on the hub's tailnet address stops answering."),
                    ));
                }
                None => {
                    body.push_str(&format!(
                        "<p>{}</p>",
                        t("Tailscale's own web interface (this device's Tailscale settings: exit node, subnet \
                           routes, sign out) is off.")
                    ));
                    body.push_str(&action(
                        "web-on",
                        t("Turn on its web interface"),
                        t("Turn on Tailscale's web interface"),
                        t("It answers on port 5252 of the hub's tailnet address, to the devices allowed to manage \
                           the hub; changing settings there asks you to sign in to Tailscale again."),
                    ));
                }
            }
            if let Some(u) = v.console_url() {
                links.push(link(u, t("Tailscale admin console")));
            }
            if !links.is_empty() {
                body.push_str(&format!("<p>{}</p>", links.join(" · ")));
            }
        }
    }
    if !v.log.is_empty() && (v.busy.is_some() || v.state != "Running") {
        body.push_str(&format!(
            "<details{}><summary>{}</summary><pre class=\"wrap\">{}</pre></details>",
            if v.busy.is_some() { " open" } else { "" },
            t("Last output"),
            esc(&v.log.join("\n"))
        ));
    }
    format!("<section class=\"card\" id=\"tailscale\"><h2>Tailscale</h2>{body}</section>")
}

fn notify_card(c: &Ctx) -> String {
    let v = get::<NotifyView>(c, Op::NotifyShow).unwrap_or_default();
    let on = !v.url.is_empty();
    let status = if on {
        format!(
            "<p>{}</p>{}",
            if v.token {
                tr!(
                    "On: messages go to <code>{url}</code> with an access token. Subscribe to that topic in the ntfy app.",
                    url = v.url
                )
            } else {
                tr!(
                    "On: messages go to <code>{url}</code>. Subscribe to that topic in the ntfy app.",
                    url = v.url
                )
            },
            button(c, "/notify/test", t("Send a test"), "", "")
        )
    } else {
        format!("<p>{}</p>", t("Off."))
    };
    let suggested = format!("https://ntfy.sh/{}", crate::notify::random_topic());
    format!(
        "<section class=\"card\" id=\"notify\"><h2>{}</h2><p class=\"hint\">{}</p>\
         {status}<form method=\"post\" action=\"/notify\" class=\"stack\">{}\
         <label>{} <input name=\"url\" value=\"{}\" placeholder=\"{}\" autocomplete=\"off\" spellcheck=\"false\"></label>\
         <p class=\"hint\">{}</p>\
         <label>{} <input name=\"token\" type=\"password\" autocomplete=\"off\" \
         placeholder=\"{}\"></label>{}{}<div><button class=\"primary\">{}</button></div></form></section>",
        t("Notifications"),
        t("Pushed to your phone with <a href=\"https://ntfy.sh\" target=\"_blank\" rel=\"noopener noreferrer\">ntfy</a> \
           when a managed machine tries to connect to the hub, a space fails or needs to sign in again, a block or \
           root time ends, or a new release is out. Use ntfy.sh with a topic nobody can guess, or your own ntfy \
           server. Messages carry names, never secrets."),
        csrf(c),
        t("Topic URL"),
        esc(&v.url),
        esc(&suggested),
        tr!(
            "Empty turns notifications off. A fresh random topic: <code>{topic}</code>",
            topic = suggested
        ),
        t("Access token, for a protected topic"),
        if v.token { t("(kept unless you type a new one)") } else { t("(optional)") },
        if v.token {
            format!(
                "<label class=\"check\"><input type=\"checkbox\" name=\"clear_token\"> {}</label>",
                t("Remove the access token")
            )
        } else {
            String::new()
        },
        code_field(),
        t("Save"),
    )
}

fn updating_page(c: &Ctx, tag: &str) -> Reply {
    let b = format!(
        "<section class=\"card narrow\"><h1>{}</h1><p>{}</p><p class=\"hint\">{}</p></section>",
        tr!("Updating to {tag}", tag = tag),
        t("The installer is running on the hub. The web UI restarts on the way, so this page reloads by itself \
           in about a minute."),
        tr!(
            "On the hub you can follow it with <code>journalctl -u {unit} -f</code>.",
            unit = ops::UPDATE_UNIT
        ),
    );
    Reply::Html(
        200,
        page_with(
            c,
            t("Updating"),
            &b,
            &Flash::default(),
            "<meta http-equiv=\"refresh\" content=\"45;url=/settings#update\">",
        ),
    )
}

fn passkeys_card(c: &Ctx, acct: &serde_json::Value) -> String {
    if acct["https"].as_bool() != Some(true) {
        return format!(
            "<section class=\"card\" id=\"passkeys\"><h2>{}</h2><p>{}</p></section>",
            t("Passkeys and security keys"),
            t("They need the web UI on HTTPS, under a name such as <code>blackthorn.example.com</code>. On the \
               hub: <code>sudo thorn web https --help</code>.")
        );
    }
    let now = crate::state::now();
    let mut rows = String::new();
    for p in acct["passkeys"].as_array().into_iter().flatten() {
        let id = p["id"].as_str().unwrap_or("");
        let added = p["added"].as_u64().unwrap_or(0);
        rows.push_str(&format!(
            "<li class=\"chat\"><div class=\"chat-main\"><span class=\"chat-title\">{}</span>\
             <span class=\"item-meta\">{}</span></div><div class=\"chat-actions\">\
             <details class=\"pop\"><summary class=\"btn\">{remove}</summary><form method=\"post\" action=\"/account/passkey-rm\" \
             class=\"stack pop-body\">{}<input type=\"hidden\" name=\"id\" value=\"{}\"><h2>{}</h2>{}\
             <div class=\"buttons\"><button class=\"danger\">{remove}</button><button type=\"button\" class=\"link\" data-close hidden>{}</button></div>\
             </form></details></div></li>",
            esc(p["name"].as_str().unwrap_or("")),
            tr!("added {when}", when = ago(now.saturating_sub(added))),
            csrf(c),
            esc(id),
            tr!("Remove passkey {name}", name = p["name"].as_str().unwrap_or("")),
            code_field(),
            t("Cancel"),
            remove = t("Remove"),
        ));
    }
    format!(
        "<section class=\"card\" id=\"passkeys\"><h2>{}</h2><p class=\"hint\">{}</p>{}\
         <form method=\"post\" action=\"/account/passkey-add\" class=\"stack passkey-add\">{}\
         <input type=\"hidden\" name=\"answer\"><label>{} <input name=\"name\" required maxlength=\"60\" \
         placeholder=\"iPhone, YubiKey, ...\"></label>{}<p class=\"dialog-error t-bad\" hidden></p>\
         <div><button class=\"primary\">{}</button></div><noscript>{}</noscript>\
         </form></section>",
        t("Passkeys and security keys"),
        t("Log in with your phone's or computer's fingerprint, face or PIN, or a hardware key (with a PIN set), \
           instead of the password and code; and confirm risky actions with it instead of a code."),
        if rows.is_empty() {
            format!("<p>{}</p>", t("None yet."))
        } else {
            format!("<ul class=\"chats\">{rows}</ul>")
        },
        csrf(c),
        t("Name"),
        code_field(),
        t("Add a passkey"),
        t("Adding a passkey needs JavaScript."),
    )
}

fn account_page(c: &Ctx, flash: &Flash) -> Reply {
    let acct = get::<serde_json::Value>(c, Op::Account).unwrap_or_default();
    let left = acct["recovery_left"].as_u64().unwrap_or(0);
    let b = format!(
        "<div class=\"page-head\"><h1>{}</h1><div class=\"buttons\">{}</div></div>{}<section class=\"row\">\
         <section class=\"card\"><h2>{}</h2><form method=\"post\" action=\"/account/password\" class=\"stack\">{}\
         <label>{} <input name=\"current\" type=\"password\" autocomplete=\"current-password\" required></label>\
         <label>{} <input name=\"new\" type=\"password\" autocomplete=\"new-password\" minlength=\"12\" required></label>\
         <label>{} <input name=\"again\" type=\"password\" autocomplete=\"new-password\" minlength=\"12\" required></label>\
         {}<div><button class=\"primary\">{}</button></div></form></section>\
         <section class=\"card\"><h2>{}</h2><p>{}</p><p class=\"hint\">{}</p>\
         <form method=\"post\" action=\"/account/totp-begin\" class=\"stack\">{}\
         <label>{} <input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" \
         pattern=\"[0-9]{{6}}\" maxlength=\"6\" required class=\"code\"></label>\
         <div><button>{}</button></div></form></section></section>{}{}\
         <p class=\"hint\">{}</p>",
        tr!("Account {name}", name = c.user),
        rename_dialog(c, "/account/rename", t("Rename account"), "new", &c.user, "", ""),
        language_card(c, false),
        t("Password"),
        csrf(c),
        t("Current password"),
        t("New password (12+ characters)"),
        t("New password again"),
        code_field(),
        t("Change password"),
        t("Authenticator app"),
        t("Moving to a new phone, or worried the old one leaked? Set up a new authenticator: the old one stops \
           working once the new one is confirmed, and you get new recovery codes."),
        tr!("{n} recovery code(s) left.", n = left),
        csrf(c),
        t("Code from your current authenticator"),
        t("Set up a new authenticator"),
        passkeys_card(c, &acct),
        sessions_card(c),
        t("Accounts are added and removed on the hub itself: <code>sudo thorn web user add &lt;name&gt;</code>, \
           <code>sudo thorn web user rm &lt;name&gt;</code>."),
    );
    Reply::Html(200, page(c, t("Account"), &b, flash))
}

/// A time, in UTC; the page's script shows it in the browser's own time.
fn when(t: u64) -> String {
    let utc = ops::rfc3339(t);
    format!(
        "<time datetime=\"{utc}\" data-local>{}</time>",
        utc.replace('T', " ")
    )
}

/// The account's logins and chat unlocks, each ended on its own.
fn sessions_card(c: &Ctx) -> String {
    let list = match get::<Vec<api::SessionView>>(c, Op::SessionList) {
        Ok(v) => v,
        Err(e) => {
            return format!(
                "<section class=\"card\" id=\"sessions\"><h2>{}</h2><p class=\"t-bad\">{}</p></section>",
                t("Logins"),
                esc(&e)
            )
        }
    };
    let now = crate::state::now();
    let mut rows = String::new();
    for x in &list {
        let what = if x.chat {
            t("may type into chats")
        } else if x.how == "passkey" {
            t("logged in with a passkey")
        } else {
            t("logged in with a password and code")
        };
        let ip = |a: &Option<IpAddr>| a.map(|a| a.to_string()).unwrap_or_else(|| "?".into());
        let from = if x.ip != x.login_ip {
            trt!(
                "{address} (logged in from {first})",
                address = ip(&x.ip),
                first = ip(&x.login_ip)
            )
        } else {
            ip(&x.ip)
        };
        let end = format!(
            "<form method=\"post\" action=\"/account/session-end\" class=\"inline\" data-confirm=\"{}\">{}\
             <input type=\"hidden\" name=\"id\" value=\"{}\"><button class=\"link danger-text\">{}</button></form>",
            if x.current && !x.chat {
                t("Log out this browser?")
            } else if x.chat {
                t("This browser will need the password and a code again to type into chats. End it?")
            } else {
                t("End this login? That browser goes back to the login page.")
            },
            csrf(c),
            esc(&x.id),
            if x.current && !x.chat { t("Log out") } else { t("End") }
        );
        rows.push_str(&format!(
            "<li class=\"chat\"><div class=\"chat-main\"><span class=\"chat-title\">{} <span class=\"hint\">({})</span>{}</span>\
             <span class=\"item-meta\">{what} · {}</span>\
             <span class=\"item-meta\" title=\"{}\"><code>{}</code></span></div>\
             <div class=\"chat-actions\">{end}</div></li>",
            tr!("{browser} on {os}", browser = x.browser, os = x.os),
            esc(&x.device),
            if x.current {
                format!(" <span class=\"badge\">{}</span>", t("this browser"))
            } else {
                String::new()
            },
            tr!(
                "from {address} · since {start} · last used {used} · ends {end}",
                address = from,
                html start = when(x.created),
                used = if now.saturating_sub(x.last_seen) < 60 {
                    t("just now").to_string()
                } else {
                    ago(now.saturating_sub(x.last_seen))
                },
                html end = when(x.expires)
            ),
            esc(&x.agent),
            esc(&x.id),
        ));
    }
    let others = list.iter().any(|x| !x.current);
    format!(
        "<section class=\"card\" id=\"sessions\"><div class=\"page-head\"><h2>{}</h2>{}</div>\
         <p class=\"hint\">{}</p>{}</section>",
        t("Logins"),
        if others {
            format!(
                "<form method=\"post\" action=\"/account/session-end-others\" class=\"inline\" \
                 data-confirm=\"{}\">{}<button>{}</button></form>",
                t("End every login and chat unlock but this browser's?"),
                csrf(c),
                t("End all others"),
            )
        } else {
            String::new()
        },
        t("Where this account is logged in, and the browsers that may type into chats. A login ends after \
           <code>web.idle_minutes</code> without use (if <code>web.idle_logout</code> is on), or \
           <code>web.session_hours</code> after it began (Settings)."),
        if rows.is_empty() {
            format!("<p>{}</p>", t("None."))
        } else {
            format!("<ul class=\"chats\">{rows}</ul>")
        }
    )
}

fn account_post(c: &Ctx, action: &str, form: &HashMap<String, String>) -> Reply {
    match action {
        "session-end" => {
            let id = f(form, "id");
            let r = get::<serde_json::Value>(c, Op::SessionEnd { id: id.into() });
            if r.is_ok() && id == c.session {
                return Reply::Redirect("/login".into(), Some(clear_cookie()));
            }
            back("/account#sessions", r.map(|_| t("ended").into()))
        }
        "language" => {
            let lang = f(form, "lang").to_string();
            let to = if f(form, "back") == "/settings#language" {
                "/settings#language"
            } else {
                "/account#language"
            };
            let r = get::<String>(c, Op::LangSet { lang: lang.clone() });
            if r.is_ok() {
                use_lang(Some(&lang));
            }
            back(to, r.map(|_| t("language saved").into()))
        }
        "session-end-others" => back(
            "/account#sessions",
            get::<serde_json::Value>(c, Op::SessionEndOthers)
                .map(|_| t("every other login ended").into()),
        ),
        "passkey-add" => back(
            "/account#passkeys",
            match serde_json::from_str(f(form, "answer")) {
                Ok(answer) => get::<String>(
                    c,
                    Op::PasskeyAdd {
                        name: f(form, "name").into(),
                        answer,
                        code: f(form, "code").into(),
                    },
                ),
                Err(_) => {
                    Err(t("the browser gave no passkey (it needs JavaScript and HTTPS)").into())
                }
            },
        ),
        "passkey-rm" => back(
            "/account#passkeys",
            get::<String>(
                c,
                Op::PasskeyRm {
                    id: f(form, "id").into(),
                    code: f(form, "code").into(),
                },
            ),
        ),
        "rename" => back(
            "/account",
            get::<String>(
                c,
                Op::AccountRename {
                    new: f(form, "new").trim().into(),
                    code: f(form, "code").into(),
                },
            )
            .map(|n| {
                trt!(
                    "you are now {name}; log in with that name from now on",
                    name = n
                )
            }),
        ),
        "password" => {
            if f(form, "new") != f(form, "again") {
                return back("/account", Err(t("the two new passwords differ").into()));
            }
            back(
                "/account",
                get::<String>(
                    c,
                    Op::AccountPassword {
                        current: f(form, "current").into(),
                        new: f(form, "new").into(),
                        code: f(form, "code").into(),
                    },
                ),
            )
        }
        "totp-begin" => match get::<serde_json::Value>(
            c,
            Op::AccountTotpBegin {
                code: f(form, "code").into(),
            },
        ) {
            Ok(v) => {
                let secret = v["secret"].as_str().unwrap_or("");
                // The QR code is our own SVG (qrcode crate output), not user input.
                let qr = v["qr"].as_str().unwrap_or("");
                let b = format!(
                    "<section class=\"card narrow\"><h1>{}</h1><ol class=\"steps\">\
                     <li>{}<div class=\"qr\">{qr}</div>\
                     <p class=\"hint\">{}</p>{}</li>\
                     <li><form method=\"post\" action=\"/account/totp-finish\" class=\"stack\">{}\
                     <label>{} <input name=\"code\" inputmode=\"numeric\" \
                     autocomplete=\"one-time-code\" pattern=\"[0-9]{{6}}\" maxlength=\"6\" required class=\"code\"></label>\
                     <button class=\"primary\">{}</button></form></li></ol>\
                     <p class=\"hint\">{}</p>\
                     <p><a href=\"/account\">{}</a></p></section>",
                    t("New authenticator"),
                    t("Scan this with your authenticator app:"),
                    t("or enter this key by hand:"),
                    copyable("totpkey", secret),
                    csrf(c),
                    t("The code the app now shows for blackthorn"),
                    t("Confirm"),
                    t("Until you confirm, your current authenticator keeps working. This expires in 10 minutes."),
                    t("Cancel"),
                );
                Reply::Html(200, page(c, t("New authenticator"), &b, &Flash::default()))
            }
            Err(e) => back("/account", Err(e)),
        },
        "totp-finish" => match get::<Vec<String>>(
            c,
            Op::AccountTotpFinish {
                code: f(form, "code").into(),
            },
        ) {
            Ok(codes) => {
                let b = format!(
                    "<section class=\"card narrow\"><h1>{}</h1><p>{}</p><p>{}</p>{}\
                     <p><a class=\"btn primary\" href=\"/account\">{}</a></p></section>",
                    t("New authenticator confirmed"),
                    t("From now on log in with the new one. Your other logins ended."),
                    t("Your new recovery codes: each works once instead of a code, if you lose the phone. Write \
                       them down now; they are not shown again."),
                    copyable("codes", &codes.join("\n")),
                    t("Done"),
                );
                Reply::Html(200, page(c, t("Recovery codes"), &b, &Flash::default()))
            }
            Err(e) if e.starts_with("start again") => back("/account", Err(e)),
            Err(e) => {
                let b = format!(
                    "<section class=\"card narrow\"><h1>{}</h1>\
                     <form method=\"post\" action=\"/account/totp-finish\" class=\"stack\">{}\
                     <label>{} <input name=\"code\" inputmode=\"numeric\" \
                     autocomplete=\"one-time-code\" pattern=\"[0-9]{{6}}\" maxlength=\"6\" required class=\"code\" autofocus></label>\
                     <button class=\"primary\">{}</button></form><p><a href=\"/account\">{}</a></p></section>",
                    t("New authenticator"),
                    csrf(c),
                    t("The code the app now shows for blackthorn"),
                    t("Confirm"),
                    t("Cancel"),
                );
                let flash = Flash {
                    ok: None,
                    err: Some(e),
                };
                Reply::Html(200, page(c, t("New authenticator"), &b, &flash))
            }
        },
        _ => back("/account", Err(t("unknown action").into())),
    }
}

fn settings_post(c: &Ctx, form: &HashMap<String, String>) -> Reply {
    let current = match get::<Vec<Setting>>(c, Op::ConfigShow) {
        Ok(s) => s,
        Err(e) => return back("/settings", Err(e)),
    };
    // Only what was changed, so the rest of the file stays as it is.
    let norm = |v: &str| {
        v.split(|ch: char| ch == ',' || ch.is_whitespace())
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let changes: Vec<(String, String)> = current
        .iter()
        .filter_map(|s| {
            let v = form.get(&s.key)?;
            (norm(v) != norm(&s.value)).then(|| (s.key.clone(), v.clone()))
        })
        .collect();
    if changes.is_empty() {
        return back("/settings", Ok(t("nothing changed").into()));
    }
    let new_lang = changes
        .iter()
        .find(|(k, _)| k == "web.language")
        .map(|(_, v)| crate::i18n::known(v.trim()).unwrap_or(crate::i18n::AUTO));
    let r = get::<ConfigChange>(
        c,
        Op::ConfigSet {
            changes,
            code: f(form, "code").into(),
        },
    );
    if let (Ok(_), Some(l)) = (&r, new_lang) {
        set_hub_lang(l);
        use_lang(Some(&c.lang));
    }
    back(
        if new_lang.is_some() {
            "/settings#language"
        } else {
            "/settings"
        },
        r.map(|r| match r.web_moved {
            Some(urls) => trt!(
                "saved {keys}; the web UI moves to {urls} in a few seconds",
                keys = r.changed.join(", "),
                urls = urls.join(" ")
            ),
            None => trt!("saved {keys}", keys = r.changed.join(", ")),
        }),
    )
}

/// Every chat of the spaces the account may see: newest first, each with
/// its space and machine; and a new one, in a space you choose.
fn chats_page(c: &Ctx, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, t("Chats"), flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let claude: Vec<&SpaceView> = o
        .spaces
        .iter()
        .filter(|s| s.has(crate::config::CLAUDE))
        .collect();
    // Each agent behind a bridge, with its space.
    let bridged: Vec<(&SpaceView, &str)> = o
        .spaces
        .iter()
        .flat_map(|s| s.bridged.iter().map(move |a| (s, a.as_str())))
        .collect();
    // (space, link, title, last written, dot, what it is doing)
    let mut rows: Vec<(&SpaceView, String, String, u64, &str, String)> = Vec::new();
    let mut errors = String::new();
    let mut error = |s: &SpaceView, e: &str| {
        errors.push_str(&format!(
            "<p class=\"t-bad\">{}: {}</p>",
            esc(&s.name),
            esc(e)
        ))
    };
    for s in &claude {
        match get::<Vec<ops::Chat>>(
            c,
            Op::ChatList {
                name: s.name.clone(),
            },
        ) {
            Ok(v) => rows.extend(v.into_iter().map(|ch| {
                (
                    *s,
                    format!("/space/{}/chat/{}", url_encode(&s.name), url_encode(&ch.id)),
                    if ch.title.is_empty() {
                        t("(no name yet)").to_string()
                    } else {
                        ch.title
                    },
                    ch.modified,
                    if ch.waiting {
                        "warn"
                    } else if ch.running {
                        "ok"
                    } else {
                        "idle"
                    },
                    format!(
                        "Claude · {}",
                        if ch.waiting {
                            t("waiting for you")
                        } else if ch.running {
                            t("running")
                        } else {
                            t("not running")
                        }
                    ),
                )
            })),
            Err(e) => error(s, &e),
        }
    }
    for (s, agent) in bridged
        .iter()
        .filter(|(s, a)| s.agent(a).is_some_and(|a| a.state == "running"))
    {
        let who = crate::config::agent_title(agent);
        match get::<Vec<crate::codex::Chat>>(
            c,
            Op::CodexChats {
                name: s.name.clone(),
                agent: Some(agent.to_string()),
                archived: false,
            },
        ) {
            Ok(v) => rows.extend(v.into_iter().map(|ch| {
                let label = chat_state_label(&ch.state);
                (
                    *s,
                    format!(
                        "/space/{}/{}/{}",
                        url_encode(&s.name),
                        url_encode(agent),
                        url_encode(&ch.id)
                    ),
                    if ch.title.is_empty() {
                        t("(no message yet)").to_string()
                    } else {
                        ch.title
                    },
                    ch.updated,
                    // Listed only while the space runs, so every chat
                    // here can be typed into: ready, like a running
                    // Claude chat, unless the agent waits or failed.
                    match ch.state.as_str() {
                        "waiting" => "warn",
                        "error" => "bad",
                        _ => "ok",
                    },
                    format!(
                        "{who} · {}",
                        if label.is_empty() { t("ready") } else { label }
                    ),
                )
            })),
            Err(e) => error(s, &e),
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.3));
    let mut b = format!("<h1>{}</h1>", t("Chats"));
    let usable = |list: &[&SpaceView]| -> String {
        list.iter()
            .filter(|s| s.level.map_or(true, |l| l >= crate::state::Level::Use))
            .map(|s| {
                format!(
                    "<option value=\"{}\">{}</option>",
                    esc(&s.name),
                    tr!(
                        "{space} (on {machines})",
                        space = s.name,
                        machines = s.hosts_text()
                    )
                )
            })
            .collect()
    };
    let claude_opts = usable(&claude);
    let mut kinds: Vec<&str> = bridged.iter().map(|(_, a)| *a).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let kinds: Vec<(&str, String)> = kinds
        .into_iter()
        .map(|k| {
            let list: Vec<&SpaceView> = bridged
                .iter()
                .filter(|(_, a)| *a == k)
                .map(|(s, _)| *s)
                .collect();
            (k, usable(&list))
        })
        .filter(|(_, opts)| !opts.is_empty())
        .collect();
    if claude_opts.is_empty() && kinds.is_empty() {
        b.push_str(&format!(
            "<p class=\"hint\">{}</p>",
            t("No space here can have chats yet: make a Claude, Codex or Antigravity space under \
               <a href=\"/spaces\">Spaces</a>.")
        ));
    }
    if !claude_opts.is_empty() {
        b.push_str(&format!(
            "<details class=\"card add\"{}><summary>{}</summary><form method=\"post\" action=\"/chats\" class=\"stack\">{}\
             <label>{} <select name=\"space\" required>{claude_opts}</select></label>{}\
             <div><button class=\"primary\">{}</button></div></form></details>",
            if rows.is_empty() { " open" } else { "" },
            t("+ New Claude chat"),
            csrf(c),
            t("Space"),
            new_chat_fields(crate::config::CLAUDE, c.chat),
            t("Start chat"),
        ));
    }
    for (agent, opts) in &kinds {
        b.push_str(&format!(
            "<details class=\"card add\"{}><summary>{}</summary><form method=\"post\" action=\"/chats\" class=\"stack\">{}\
             <input type=\"hidden\" name=\"agent\" value=\"{}\">\
             <label>{} <select name=\"space\" required>{opts}</select></label>{}\
             <div><button class=\"primary\">{}</button></div></form></details>",
            if rows.is_empty() { " open" } else { "" },
            tr!("+ New {agent} chat", agent = crate::config::agent_title(agent)),
            csrf(c),
            esc(agent),
            t("Space"),
            new_chat_fields(agent, true),
            t("Start chat"),
        ));
    }
    b.push_str(&errors);
    if rows.is_empty() {
        b.push_str(&format!("<p>{}</p>", t("No chats yet.")));
    } else {
        b.push_str("<div class=\"items\">");
        for (s, href, title, modified, dot, doing) in &rows {
            b.push_str(&format!(
                "<article class=\"item\"><div class=\"item-head\"><span class=\"dot {dot}\"></span>\
                 <a class=\"item-name\" href=\"{}\">{}</a></div>\
                 <p class=\"item-meta\">{}</p></article>",
                esc(href),
                esc(title),
                tr!(
                    "on {machines} · space <a href=\"{url}\">{space}</a> · {doing} · last written {when}",
                    machines = s.hosts_text(),
                    url = format!("/space/{}", url_encode(&s.name)),
                    space = s.name,
                    doing = doing,
                    html when = when(*modified)
                ),
            ));
        }
        b.push_str("</div>");
    }
    Reply::Html(200, page(c, t("Chats"), &b, flash))
}

// ---------------------------------------------------------- Codex chats
//
// Codex spaces have chats of their own (see codex.rs): a list on the space
// page, a page for each chat with what Codex says and does, and what it
// asks to be allowed, answered with buttons.

/// The unlock form for typing into chats from this browser, sent to `to`.
/// Where a sign-in link leads, beside its button. The link is read off
/// the space's own terminal, so one that leads elsewhere than a provider
/// the hub knows says so.
fn login_host_note(url: &str) -> String {
    let host = ops::url_host(url);
    if ops::login_host_known(host) {
        format!("<code>{}</code>", esc(host))
    } else {
        format!(
            "<code>{}</code> <span class=\"t-bad\">{}</span>",
            esc(host),
            t("This is not a sign-in address the hub knows. Open it only if you expect it.")
        )
    }
}

thread_local! {
    /// This request's page has the unlock form already: see `unlock_once`.
    static UNLOCK_SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The unlock form where a page first needs it; where it would need it
/// again (a space of several agents), a line that points to that one.
fn unlock_once(c: &Ctx, to: &str, agent: &str) -> String {
    if UNLOCK_SHOWN.with(|u| u.replace(true)) {
        return format!(
            "<p class=\"hint\"><a href=\"#unlock\">{}</a></p>",
            t("Unlock this browser first (the form above) to type here.")
        );
    }
    unlock_form(c, to, agent)
}

fn unlock_form(c: &Ctx, to: &str, agent: &str) -> String {
    format!(
        "<form method=\"post\" action=\"{}\" id=\"unlock\" class=\"card stack chat-unlock\">{}\
         <h2>{}</h2><p class=\"hint\">{}</p>\
         <label>{} <input name=\"password\" type=\"password\" autocomplete=\"current-password\" required></label>\
         {}<div><button class=\"primary\">{}</button></div></form>",
        esc(to),
        csrf(c),
        t("Type into chats from this browser"),
        tr!(
            "A message here is a message from you, to {agent}, which can change your machines. Confirm it is you, \
             once for this browser: it stays unlocked as long as a login lasts (<code>web.session_hours</code>), \
             and the Account page lists it.",
            agent = agent
        ),
        t("Password"),
        code_field(),
        t("Unlock"),
    )
}

/// A bridged chat's state ("working", "waiting"…) in the page's language;
/// empty while it is idle.
fn chat_state_label(state: &str) -> &'static str {
    match state {
        "working" => t("working"),
        "waiting" => t("waiting for you"),
        "error" => t("error"),
        _ => "",
    }
}

/// The archived chats of a space's agent, each with a way back into the
/// list, under a box that shows or hides them.
fn archived_chats(c: &Ctx, s: &SpaceView, agent: &str, shown: bool) -> String {
    let n = url_encode(&s.name);
    let a = url_encode(agent);
    let toggle = format!(
        "<form method=\"get\" action=\"/space/{n}#{a}-chats\" class=\"archived-toggle\" data-auto>\
         <label class=\"check\"><input type=\"checkbox\" name=\"archived\" value=\"1\"{}> <span>{}</span></label>\
         <noscript><button class=\"link\">{}</button></noscript></form>",
        if shown { " checked" } else { "" },
        t("Show archived chats"),
        t("Apply"),
    );
    if !shown {
        return toggle;
    }
    let can_manage = s.level.unwrap_or(crate::state::Level::Owner) >= crate::state::Level::Manage;
    let now = crate::state::now();
    let rows = match get::<Vec<crate::codex::Chat>>(
        c,
        Op::CodexChats {
            name: s.name.clone(),
            agent: Some(agent.into()),
            archived: true,
        },
    ) {
        Err(e) => format!("<p class=\"t-bad\">{}</p>", esc(&e)),
        Ok(v) if v.is_empty() => format!("<p class=\"hint\">{}</p>", t("No archived chats.")),
        Ok(v) => {
            let rows: String = v
                .iter()
                .map(|ch| {
                    let back = if can_manage {
                        button(
                            c,
                            &format!("/space/{n}/{a}/{}/unarchive", url_encode(&ch.id)),
                            t("Bring back"),
                            "",
                            "",
                        )
                    } else {
                        String::new()
                    };
                    format!(
                        "<li class=\"chat\"><div class=\"chat-main\"><span class=\"chat-title\">{}</span>\
                         <span class=\"item-meta\">{} · <code>{}</code></span></div>\
                         <div class=\"chat-actions\">{back}</div></li>",
                        esc(if ch.title.is_empty() { t("(no message yet)") } else { ch.title.as_str() }),
                        ago(now.saturating_sub(ch.updated)),
                        esc(crate::codex::short_id(&ch.id)),
                    )
                })
                .collect();
            format!("<ul class=\"chats\">{rows}</ul>")
        }
    };
    format!(
        "{toggle}<h3>{}</h3><p class=\"hint\">{}</p>{rows}",
        t("Archived chats"),
        t("Bring a chat back to open it and go on with it."),
    )
}

fn codex_chats_card(c: &Ctx, s: &SpaceView, agent: &str, archived: bool) -> String {
    let n = url_encode(&s.name);
    let lvl = s.level.unwrap_or(crate::state::Level::Owner);
    let can_use = lvl >= crate::state::Level::Use;
    let who = crate::config::agent_title(agent);
    let running = s.agent(agent).is_some_and(|a| a.state == "running");
    let list = if running {
        get::<Vec<crate::codex::Chat>>(
            c,
            Op::CodexChats {
                name: s.name.clone(),
                agent: Some(agent.into()),
                archived: false,
            },
        )
    } else {
        Ok(Vec::new())
    };
    let now = crate::state::now();
    let rows = match &list {
        Err(e) => format!("<p class=\"t-bad\">{}</p>", esc(e)),
        Ok(v) if v.is_empty() && running => format!("<p>{}</p>", t("No chats yet.")),
        Ok(v) if v.is_empty() => {
            format!(
                "<p class=\"hint\">{}</p>",
                tr!(
                    "Start the space to see its chats and talk to {agent}.",
                    agent = who
                )
            )
        }
        Ok(v) => {
            let rows: String = v
                .iter()
                .map(|ch| {
                    let state = chat_state_label(&ch.state);
                    let badge = match ch.state.as_str() {
                        "" => String::new(),
                        "waiting" => format!("<span class=\"badge warn\">{state}</span>"),
                        "error" => format!("<span class=\"badge bad\">{state}</span>"),
                        _ => format!("<span class=\"badge ok\">{state}</span>"),
                    };
                    format!(
                        "<li class=\"chat\"><div class=\"chat-main\"><a class=\"chat-title\" href=\"/space/{n}/{a}/{id}\">{}</a>\
                         <span class=\"item-meta\">{} · <code>{}</code></span></div><div class=\"chat-actions\">{badge}</div></li>",
                        esc(if ch.title.is_empty() { t("(no message yet)") } else { ch.title.as_str() }),
                        ago(now.saturating_sub(ch.updated)),
                        esc(crate::codex::short_id(&ch.id)),
                        a = url_encode(agent),
                        id = esc(&ch.id),
                    )
                })
                .collect();
            format!("<ul class=\"chats\">{rows}</ul>")
        }
    };
    let start = if !can_use || !running {
        String::new()
    } else if !c.chat {
        unlock_once(c, &format!("/space/{n}/codex-unlock"), &who)
    } else {
        let models = get::<Vec<crate::codex::Model>>(
            c,
            Op::CodexModels {
                name: s.name.clone(),
                agent: Some(agent.into()),
            },
        )
        .unwrap_or_default();
        pop_dialog(
            c,
            &format!("/space/{n}/codex-new"),
            t("+ New chat"),
            "primary",
            t("New chat"),
            &format!(
                "<input type=\"hidden\" name=\"agent\" value=\"{}\">{}{}<p class=\"hint\">{}</p>",
                esc(agent),
                new_chat_fields(agent, true),
                if models.is_empty() {
                    String::new()
                } else {
                    codex_model_picker(&models, "", "", false)
                },
                t("Add files and pictures in the chat, once it has started.")
            ),
            t("Start chat"),
        )
    };
    // The button beside the heading, as for Claude; the unlock form, which
    // comes first, below it.
    let (button, start) = if start.starts_with("<details") {
        (start, String::new())
    } else {
        (String::new(), start)
    };
    // Archived chats are the agent's to list: only while it runs.
    let old = if running && list.is_ok() {
        archived_chats(c, s, agent, archived)
    } else {
        String::new()
    };
    format!(
        "<section class=\"card\" id=\"{}-chats\"><div class=\"page-head\"><h2>{}</h2>{button}</div>\
         <p class=\"hint\">{}</p>{start}{rows}{old}</section>",
        esc(agent),
        if s.agents.len() > 1 {
            tr!("{agent} chats", agent = who)
        } else {
            t("Chats").to_string()
        },
        tr!(
            "Each chat is a conversation of its own. {agent} runs commands in the space without asking for most; \
             when it does ask, the chat shows what and waits for your answer.",
            agent = who
        ),
    )
}

/// Remote Control for a Codex space: on or off, a pairing code for a
/// device, and the devices paired.
/// Which permission requests of a space's ACP agent the hub allows by
/// itself: the words and the form.
fn auto_allow_form(c: &Ctx, s: &SpaceView, a: &crate::ops::AgentView) -> String {
    let n = url_encode(&s.name);
    let agent = crate::config::agent_title(&a.agent);
    let now = if a.auto_allow.is_empty() {
        "ask"
    } else {
        a.auto_allow.as_str()
    };
    let choice = |value: &str, label: &str, hint: &str| {
        format!(
            "<label class=\"check\"><input type=\"radio\" name=\"allow\" value=\"{value}\"{}> {label}</label>{}",
            if value == now { " checked" } else { "" },
            if hint.is_empty() {
                String::new()
            } else {
                format!("<p class=\"hint\">{hint}</p>")
            }
        )
    };
    format!(
        "<p>{}</p><form method=\"post\" action=\"/space/{n}/auto-allow\" class=\"stack\">{}\
         <input type=\"hidden\" name=\"agent\" value=\"{}\">{}{}{}\
         <label>{} <input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" \
         pattern=\"[0-9]{{6}}\" maxlength=\"6\" class=\"code\"></label>\
         <p class=\"hint\">{}</p><div class=\"buttons\"><button class=\"primary\">{}</button></div></form>",
        tr!(
            "What {agent} asks before it acts waits for an answer here, unless this allows it.",
            agent = agent
        ),
        csrf(c),
        esc(&a.agent),
        choice("ask", t("Ask every time"), ""),
        choice(
            "ssh",
            t("Allow ssh and scp to its machines"),
            t("A command made only of ssh and scp to this space's machines, with plain options and \
               local files only in /tmp, runs without asking: what it does on a machine is then up to \
               the access this space has there. Anything else still asks.")
        ),
        choice(
            "all",
            t("Allow everything"),
            t("Nothing waits for you: the access each machine gives this space is the only limit.")
        ),
        t("Authenticator code"),
        t("Needed to allow more; not to ask again."),
        t("Save"),
    )
}

/// The permission requests of an ACP agent other than Antigravity.
fn auto_allow_card(c: &Ctx, s: &SpaceView, a: &crate::ops::AgentView) -> String {
    format!(
        "<section class=\"card\" id=\"permissions\"><h2>{}</h2>{}</section>",
        t("Permission requests"),
        auto_allow_form(c, s, a)
    )
}

/// An Antigravity space's settings: its permission requests, and Remote
/// Control for the Antigravity app (on or off, and its name there).
fn antigravity_space_card(c: &Ctx, s: &SpaceView, a: &crate::ops::AgentView) -> String {
    let n = url_encode(&s.name);
    let (status, on, confirm, label, class) = if s.antigravity_remote {
        (
            tr!(
                "On: the Antigravity app lists it as <b>{name}</b>, under Remote Control.",
                name = s.antigravity_name
            ),
            "off",
            t("Turn off Remote Control? The Antigravity app can no longer reach this space, and what its \
               chats are doing stops."),
            t("Turn Remote Control off"),
            "",
        )
    } else {
        (
            tr!(
                "Off. Turned on, the Antigravity app lists it as <b>{name}</b>.",
                name = s.antigravity_name
            ),
            "on",
            t("Turn on Remote Control for the Antigravity app?"),
            t("Turn Remote Control on"),
            "primary",
        )
    };
    format!(
        "<section class=\"card\" id=\"antigravity\"><h2>Antigravity</h2>\
         <h3 id=\"permissions\">{}</h3>{}\
         <h3 id=\"antigravity-app\">{}</h3><p>{status}</p><p class=\"hint\">{}</p>\
         <div class=\"buttons\"><form method=\"post\" action=\"/space/{n}/antigravity-remote\" class=\"inline\" \
         data-confirm=\"{}\">{}<input type=\"hidden\" name=\"on\" value=\"{on}\"><button class=\"{class}\">{}</button>\
         </form>{}</div></section>",
        t("Permission requests"),
        auto_allow_form(c, s, a),
        t("Antigravity app"),
        t("Turned on, the Antigravity app (antigravity.google.com, signed in to the Google account this \
           space uses) lists this space and can start chats in it, on its machines and under the same \
           rules. The app's chats are its own: they are not on this page, and the chats here are not in \
           the app (two Antigravity processes on one chat would each go their own way). It goes through \
           Google: the hub connects out, nothing connects in. The app's chats ask for permission in the \
           app; on machines set up for it, what they run is recorded as always."),
        esc(confirm),
        csrf(c),
        label,
        rename_dialog(
            c,
            &format!("/space/{n}/antigravity-name"),
            t("Rename in the Antigravity app"),
            "app_name",
            &s.antigravity_name,
            "",
            "",
        ),
    )
}

fn codex_remote_card(c: &Ctx, s: &SpaceView) -> String {
    let n = esc(&s.name);
    let head = format!(
        "<section class=\"card\" id=\"codex-app\"><h2>{}</h2>",
        t("Codex app")
    );
    if !s.codex_remote {
        return format!(
            "{head}<p>{}</p><p class=\"hint\">{}</p><div class=\"buttons\"><form method=\"post\" \
             action=\"/space/{n}/codex-remote\" class=\"inline\" data-confirm=\"{}\">{}<input type=\"hidden\" name=\"on\" value=\"on\">\
             <button class=\"primary\">{}</button></form></div></section>",
            t("Off: Codex's chats are reached from this hub only."),
            t("Turned on, the Codex app on your phone or computer (signed in to the ChatGPT account this space \
               uses) can start and continue its chats too, once paired with a code from here. It goes through \
               OpenAI's relay: the hub connects out, nothing connects in."),
            t("Turn on Remote Control? Codex restarts, and what it is doing stops."),
            csrf(c),
            t("Turn Remote Control on"),
        );
    }
    let r = get::<crate::codex::Remote>(
        c,
        Op::CodexRemote {
            name: s.name.clone(),
        },
    );
    let (status, connected) = match &r {
        Ok(r) if r.status == "connected" => (
            tr!(
                "On: connected. The Codex app lists it as <b>{name}</b>, its chats in <code>{dir}</code>.",
                name = r.name,
                dir = s.rc_name
            ),
            true,
        ),
        Ok(r) if r.status == "errored" => (
            t("On, but Codex could not reach OpenAI's relay; it tries again by itself. Check that the \
               space is signed in with ChatGPT (Remote Control does not work with an API key).")
            .to_string(),
            false,
        ),
        Ok(r) if !r.on => (t("On, once Codex restarts.").to_string(), false),
        Ok(_) => (t("On: connecting…").to_string(), false),
        Err(_) => (t("On, while Codex runs (it is not running now).").to_string(), false),
    };
    let listed = connected.then(|| {
        get::<Vec<crate::codex::Device>>(
            c,
            Op::CodexDevices {
                name: s.name.clone(),
            },
        )
    });
    // A code asked for and not used yet: shown in a pop-up, open as the
    // page loads, until it runs out or one more device is paired. Closed,
    // it stays closed for this code (app.js remembers), and the card's
    // button opens it again.
    let code = match (&r, &listed) {
        (Ok(r), Some(l)) if connected => r
            .pairing
            .as_ref()
            .filter(|p| l.as_ref().map(|l| l.len() <= p.before).unwrap_or(true)),
        _ => None,
    };
    let code_html = match code {
        Some(p) => {
            let left = p.expires - i64::try_from(crate::state::now()).unwrap_or(0);
            let mins = (left.max(0) + 59) / 60;
            format!(
                "<details class=\"pop\" open data-once=\"pair-{code}\"><summary class=\"btn primary\">{show}</summary>\
                 <div class=\"pop-body stack\" role=\"dialog\" aria-label=\"{title}\">\
                 <h2>{title}</h2><p>{enter}</p><p class=\"pair-code\"><code class=\"big-code\">{code}</code></p>\
                 <p class=\"hint\">{works}</p><div class=\"buttons\">\
                 <button type=\"button\" class=\"primary\" data-close hidden>{done}</button></div></div></details>",
                code = esc(&p.code),
                show = t("Show the pairing code"),
                title = t("Pairing code"),
                enter = t("In the Codex app on the device to pair: <b>Settings › Connections</b>, add a device, and enter"),
                works = if mins == 1 {
                    t("It works for 1 more minute, for the ChatGPT account this space uses. Once the app takes it, \
                       reload this page: the device shows on the card.")
                    .to_string()
                } else {
                    tr!(
                        "It works for {n} more minutes, for the ChatGPT account this space uses. Once the app takes \
                         it, reload this page: the device shows on the card.",
                        n = mins
                    )
                },
                done = t("Done"),
            )
        }
        None => String::new(),
    };
    let devices = match listed {
        Some(Ok(list)) if list.is_empty() => {
            format!("<p class=\"hint\">{}</p>", t("No device paired yet."))
        }
        Some(Ok(list)) => {
            let now = crate::state::now();
            let rows: String = list
                .iter()
                .map(|d| {
                    format!(
                        "<li><b>{}</b> <span class=\"hint\">{}{}</span><div class=\"buttons\">{}</div></li>",
                        esc(&d.name),
                        if d.what.is_empty() {
                            String::new()
                        } else {
                            format!("{} · ", esc(&d.what))
                        },
                        if d.seen == 0 {
                            t("not seen yet").to_string()
                        } else {
                            trt!("seen {when}", when = ago(now.saturating_sub(d.seen)))
                        },
                        button(
                            c,
                            &format!("/space/{}/codex-unpair", s.name),
                            t("Remove"),
                            "danger",
                            &format!(
                                "<input type=\"hidden\" name=\"device\" value=\"{}\">",
                                esc(&d.id)
                            ),
                        )
                    )
                })
                .collect();
            format!("<ul class=\"list\">{rows}</ul>")
        }
        Some(Err(e)) => format!(
            "<p class=\"hint\">{}</p>",
            tr!("The paired devices could not be read: {error}", error = e)
        ),
        None => String::new(),
    };
    let pair = if !code_html.is_empty() {
        code_html
    } else if connected {
        pop_dialog(
            c,
            &format!("/space/{n}/codex-pair"),
            t("Pair a device"),
            "primary",
            t("Pair a device"),
            &format!(
                "<p>{}</p>{}",
                t("Gets a code to enter in the Codex app on your computer or phone (<b>Settings › \
                   Connections</b>, add a device). The app must be signed in to the ChatGPT account this space \
                   uses. The code shows here next and works for a few minutes."),
                code_field()
            ),
            t("Get a code"),
        )
    } else {
        String::new()
    };
    format!(
        "{head}<p>{status}</p>{devices}<div class=\"buttons\">{pair}<form method=\"post\" \
         action=\"/space/{n}/codex-remote\" class=\"inline\" data-confirm=\"{}\">{}<input type=\"hidden\" name=\"on\" \
         value=\"off\"><button>{}</button></form></div></section>",
        t("Turn off Remote Control? Codex restarts, and the Codex app can no longer reach it."),
        csrf(c),
        t("Turn Remote Control off"),
    )
}

/// What a Codex chat says and does, as HTML. Each foldable part has an id,
/// so the page keeps it open when it redraws.
fn codex_items_html(n: &str, agent: &str, items: &[crate::codex::Item]) -> String {
    let mut out = String::new();
    for it in items {
        let id = esc(&it.id);
        match it.kind.as_str() {
            "user" => out.push_str(&format!(
                "<div class=\"msg user\">{}{}{}</div>",
                it.by
                    .as_ref()
                    .map(|b| format!("<span class=\"by\">{}</span>", esc(b)))
                    .unwrap_or_default(),
                if it.text.is_empty() {
                    String::new()
                } else {
                    format!("<div class=\"bubble\">{}</div>", esc(&it.text))
                },
                sent_files_html(n, agent, &it.files)
            )),
            "agent" => out.push_str(&format!(
                "<div class=\"msg assistant\">{}</div>",
                crate::markdown::to_html(&it.text)
            )),
            "plan" => out.push_str(&format!(
                "<div class=\"msg assistant plan\"><p class=\"item-meta\">{}</p>{}</div>",
                t("Plan"),
                crate::markdown::to_html(&it.text)
            )),
            "reasoning" => out.push_str(&format!(
                "<details class=\"tool thinking\" data-id=\"{id}\"><summary>{}</summary>\
                 <div class=\"msg assistant\">{}</div></details>",
                t("Thinking"),
                crate::markdown::to_html(&it.text)
            )),
            "command" => {
                let first = it.text.lines().next().unwrap_or("");
                let more = if it.text.lines().nth(1).is_some() { " …" } else { "" };
                let status = match (it.status.as_str(), it.exit) {
                    ("inProgress", _) => format!("<span class=\"badge ok\">{}</span>", t("running")),
                    ("declined", _) => format!("<span class=\"badge\">{}</span>", t("declined")),
                    (_, Some(0)) => String::new(),
                    (_, Some(e)) => format!(
                        "<span class=\"badge bad\">{}</span>",
                        tr!("exit {code}", code = e)
                    ),
                    ("failed", None) => format!("<span class=\"badge bad\">{}</span>", t("failed")),
                    _ => String::new(),
                };
                let cmd = if more.is_empty() {
                    String::new()
                } else {
                    format!("{}\n\n", crate::highlight::highlight("bash", &it.text))
                };
                out.push_str(&format!(
                    "<details class=\"tool\" data-id=\"{id}\"><summary><span class=\"tool-name\">$</span> <code>{}{more}</code> {status}</summary>\
                     <pre class=\"code\">{cmd}{}</pre></details>",
                    esc(first),
                    if it.detail.is_empty() { t("(no output)").to_string() } else { esc(&it.detail) }
                ));
            }
            "files" => {
                let lines: Vec<&str> = it.text.lines().collect();
                let summary = match lines.as_slice() {
                    [] => t("files").to_string(),
                    [one] => one.to_string(),
                    [first, rest @ ..] => trt!("{first} and {n} more", first = first, n = rest.len()),
                };
                let diff: String = it
                    .detail
                    .lines()
                    .map(|l| {
                        let class = if l.starts_with("+++") || l.starts_with("---") {
                            "head"
                        } else if l.starts_with('+') {
                            "add"
                        } else if l.starts_with('-') {
                            "del"
                        } else {
                            ""
                        };
                        format!("<span class=\"{class}\">{}</span>\n", esc(l))
                    })
                    .collect();
                let status = match it.status.as_str() {
                    "declined" => format!(" <span class=\"badge\">{}</span>", t("declined")),
                    "failed" => format!(" <span class=\"badge bad\">{}</span>", t("failed")),
                    "inProgress" => format!(" <span class=\"badge ok\">{}</span>", t("changing")),
                    _ => String::new(),
                };
                out.push_str(&format!(
                    "<details class=\"tool\" data-id=\"{id}\"><summary><span class=\"tool-name\">{}</span> <code>{}</code>{status}</summary>\
                     <pre class=\"code\">{diff}</pre></details>",
                    t("Edit"),
                    esc(&summary)
                ));
            }
            "tool" | "search" => out.push_str(&format!(
                "<details class=\"tool\" data-id=\"{id}\"><summary><span class=\"tool-name\">{}</span> <code>{}</code></summary>\
                 <pre class=\"code\">{}</pre></details>",
                if it.kind == "search" { t("Search") } else { t("Tool") },
                esc(&it.text),
                esc(&it.detail)
            )),
            "error" => out.push_str(&format!("<div class=\"msg note t-bad\">{}</div>", esc(&it.text))),
            _ => out.push_str(&format!("<div class=\"msg note\">{}</div>", esc(&it.text))),
        }
    }
    out
}

/// What Codex waits on, and whether it works, with what can be done.
fn codex_state_html(c: &Ctx, n: &str, id: &str, feed: &crate::codex::Feed) -> String {
    let may = c.chat && may_use_level(feed.level);
    let who = if feed.who.is_empty() {
        "Codex"
    } else {
        feed.who.as_str()
    };
    let here = format!("/space/{n}/{}/{}", url_encode(&feed.agent), esc(id));
    let action = format!("{here}/answer");
    let mut out = String::new();
    for a in &feed.asks {
        let what = match a.kind.as_str() {
            "command" => tr!("{agent} asks to run", agent = who),
            "files" => tr!("{agent} asks to change files", agent = who),
            "permissions" => tr!("{agent} asks for more access", agent = who),
            _ => tr!("{agent} asks", agent = who),
        };
        let body = match a.kind.as_str() {
            "command" => format!(
                "<pre class=\"code\">{}</pre><p class=\"hint\">{}</p>",
                crate::highlight::highlight("bash", &a.text),
                esc(&a.detail)
            ),
            "question" => String::new(),
            _ => format!(
                "{}<pre class=\"code\">{}</pre>",
                if a.text.is_empty() {
                    String::new()
                } else {
                    format!("<p>{}</p>", esc(&a.text))
                },
                esc(&a.detail)
            ),
        };
        let buttons = if !may {
            String::new()
        } else if a.kind == "question" {
            let qs: String = a
                .questions
                .iter()
                .map(|q| {
                    let name = format!("q-{}", esc(&q.id));
                    let opts: String = q
                        .options
                        .iter()
                        .enumerate()
                        .map(|(i, (label, about))| {
                            format!(
                                "<label class=\"check\"><input type=\"radio\" name=\"{name}\" value=\"{}\"{}> <b>{}</b> \
                                 <span class=\"hint\">{}</span></label>",
                                esc(label),
                                if i == 0 { " checked" } else { "" },
                                esc(label),
                                esc(about)
                            )
                        })
                        .collect();
                    let other = if q.other || q.options.is_empty() {
                        format!(
                            "<label>{} <input name=\"{name}-other\" type=\"{}\" autocomplete=\"off\"></label>",
                            if q.options.is_empty() { t("Answer") } else { t("Or your own answer") },
                            if q.secret { "password" } else { "text" }
                        )
                    } else {
                        String::new()
                    };
                    format!(
                        "<fieldset><legend>{}</legend><p>{}</p>{opts}{other}</fieldset>",
                        esc(&q.header),
                        esc(&q.question)
                    )
                })
                .collect();
            format!(
                "<form method=\"post\" action=\"{action}\" class=\"stack codex-answer\">{}\
                 <input type=\"hidden\" name=\"ask\" value=\"{}\">{qs}<div class=\"buttons\">\
                 <button name=\"decision\" value=\"accept\" class=\"primary\">{}</button>\
                 <button name=\"decision\" value=\"decline\">{}</button></div></form>",
                csrf(c),
                a.key,
                t("Answer"),
                t("Skip"),
            )
        } else {
            let b = |d: &str, label: &str, class: &str| {
                format!(
                    "<form method=\"post\" action=\"{action}\" class=\"inline codex-answer\">{}\
                     <input type=\"hidden\" name=\"ask\" value=\"{}\"><input type=\"hidden\" name=\"decision\" value=\"{d}\">\
                     <button class=\"{class}\">{label}</button></form>",
                    csrf(c),
                    a.key
                )
            };
            format!(
                "<div class=\"buttons\">{}{}{}{}</div>",
                b("accept", t("Allow once"), "primary"),
                b("session", t("Allow for this chat"), ""),
                b("decline", t("Decline"), ""),
                b("cancel", t("Decline and stop"), "danger")
            )
        };
        out.push_str(&format!(
            "<div class=\"chat-state asking\"><b>{what}</b>{body}{buttons}</div>"
        ));
    }
    if !feed.asks.is_empty() && !may {
        out.push_str(&format!(
            "<p class=\"hint\">{}</p>",
            if c.chat {
                t("Answering needs <b>use</b> of the space.")
            } else {
                t("To answer, unlock this browser below.")
            }
        ));
    }
    match feed.state.as_str() {
        "working" => out.push_str(&format!(
            "<div class=\"chat-state busy\"><span class=\"dot\"></span>{}{}</div>",
            tr!("{agent} is working", agent = who),
            if may {
                format!(
                    "<form method=\"post\" action=\"{here}/stop\" class=\"inline codex-stop\">{}\
                     <button>{}</button></form>",
                    csrf(c),
                    t("Stop")
                )
            } else {
                String::new()
            }
        )),
        "error" => out.push_str(&format!(
            "<div class=\"chat-state\">{}</div>",
            tr!(
                "{agent} hit an error in this chat; a new message tries again.",
                agent = who
            )
        )),
        _ => {}
    }
    if !feed.notice.is_empty() && !feed.state.is_empty() {
        out.push_str(&format!("<p class=\"hint\">{}</p>", esc(&feed.notice)));
    }
    if !feed.queued.is_empty() {
        let act = |action: &str, key: &str, label: &str, class: &str| {
            if !may {
                return String::new();
            }
            format!(
                "<form method=\"post\" action=\"{here}/{action}\" class=\"inline codex-stop\">{}{key}\
                 <button class=\"{class}\">{label}</button></form>",
                csrf(c)
            )
        };
        let messages: String = feed
            .queued
            .iter()
            .map(|q| {
                let text = if q.text.trim().is_empty() {
                    String::new()
                } else {
                    format!("<div class=\"bubble\">{}</div>", esc(&q.text))
                };
                let key = format!("<input type=\"hidden\" name=\"key\" value=\"{}\">", q.key);
                format!(
                    "<div class=\"msg user\">{text}{}{}</div>",
                    sent_files_html(n, &feed.agent, &q.with.files),
                    act("unqueue", &key, t("Remove"), "link")
                )
            })
            .collect();
        out.push_str(&if feed.held {
            queued_html(
                t("Not sent: these waited when the work stopped."),
                &messages,
                &act("resume", "", t("Send now"), "primary"),
            )
        } else {
            queued_html(
                &tr!(
                    "Queued: sent when {agent} is done with the message before.",
                    agent = who
                ),
                &messages,
                "",
            )
        });
    }
    out
}

fn may_use_level(l: Option<crate::state::Level>) -> bool {
    l.map_or(true, |l| l >= crate::state::Level::Use)
}

fn codex_page(
    c: &Ctx,
    name: &str,
    agent: &str,
    id: &str,
    query: &HashMap<String, String>,
    flash: &Flash,
) -> Reply {
    let n = url_encode(name);
    if !crate::codex::id_ok(id) {
        return not_found(c, flash);
    }
    let turns: u32 = query
        .get("turns")
        .and_then(|t| t.parse().ok())
        .unwrap_or(30);
    let feed = match get::<crate::codex::Feed>(
        c,
        Op::CodexFeed {
            name: name.into(),
            agent: Some(agent.into()),
            id: id.into(),
            since: 0,
            turns,
        },
    ) {
        Ok(f) => f,
        Err(e) => {
            let body = format!(
                "<p><a href=\"/space/{n}#{agent}-chats\">← {}</a></p><section class=\"card\"><p class=\"t-bad\">{}</p></section>",
                esc(name),
                esc(&e)
            );
            return Reply::Html(404, page(c, t("Chat"), &body, flash));
        }
    };
    // A link from before each agent had an address of its own.
    if feed.agent != agent {
        let q = query
            .get("turns")
            .map_or(String::new(), |_| format!("?turns={turns}"));
        return Reply::Redirect(
            format!("/space/{n}/{}/{id}{q}", url_encode(&feed.agent)),
            None,
        );
    }
    let here = format!("/space/{n}/{agent}/{}", esc(id));
    let may = may_use_level(feed.level);
    let who = if feed.who.is_empty() {
        "Codex"
    } else {
        feed.who.as_str()
    };
    let new_view = NEW_VIEW.with(|v| v.get());
    let composer = if !may {
        format!(
            "<p class=\"hint\">{}</p>",
            t("You may read this chat; typing into it needs <b>use</b> of the space.")
        )
    } else if !c.chat {
        unlock_form(c, &format!("{here}/unlock"), who)
    } else {
        let models = get::<Vec<crate::codex::Model>>(
            c,
            Op::CodexModels {
                name: name.into(),
                agent: Some(agent.into()),
            },
        )
        .unwrap_or_default();
        let picker = codex_model_picker(&models, &feed.model, &feed.effort, true);
        if new_view {
            format!("<div class=\"composer-foot\">{picker}</div>")
        } else {
            format!(
            "<form method=\"post\" action=\"{here}/send\" id=\"composer\" class=\"composer\">{}\
             <div id=\"attached\" class=\"attached\"></div>\
             <div class=\"composer-row\">\
             <button type=\"button\" class=\"plus\" id=\"attach\" aria-label=\"{attach}\" \
             title=\"{attach}\" hidden>+</button>\
             <textarea name=\"text\" id=\"chat-text\" rows=\"1\" placeholder=\"{}\"></textarea>\
             <button class=\"primary send\">{}</button></div>\
             <div class=\"composer-foot\">{}</div>\
             <input type=\"file\" id=\"chat-file\" multiple hidden></form>",
            csrf(c),
            tr!("Message {agent}", agent = who),
            t("Send"),
            picker,
            attach = t("Add files or pictures"),
        )
        }
    };
    let export = (if feed.level >= Some(crate::state::Level::Manage) {
        move_pop(c, name, &here, false)
    } else {
        String::new()
    }) + &export_pop(&here);
    let rename = if may {
        pop_dialog(
            c,
            &format!("{here}/rename"),
            t("Rename"),
            "",
            t("Rename this chat"),
            &format!(
                "<label>{} <input name=\"title\" value=\"{}\" required maxlength=\"100\" autocomplete=\"off\"></label>",
                t("New name"),
                esc(&feed.title)
            ),
            t("Save"),
        )
    } else {
        String::new()
    };
    let archive = if feed
        .level
        .map_or(true, |l| l >= crate::state::Level::Manage)
    {
        format!(
            "<form method=\"post\" action=\"{here}/archive\" class=\"inline\" data-confirm=\"{}\">\
             {}<button class=\"link\">{}</button></form>\
             <form method=\"post\" action=\"{here}/delete\" class=\"inline\" data-confirm=\"{}\">{}\
             <button class=\"link danger-text\">{}</button></form>",
            t("Archive this chat? It is kept; it leaves this list."),
            csrf(c),
            t("Archive"),
            t("Delete this chat for good? It cannot be brought back."),
            csrf(c),
            t("Delete"),
        )
    } else {
        String::new()
    };
    let view = |to: &str, label: &str| {
        format!(
            "<form method=\"post\" action=\"{here}/view\" class=\"inline\">{}\
             <button name=\"view\" value=\"{to}\" class=\"link\">{label}</button></form>",
            csrf(c)
        )
    };
    let switch = if new_view {
        view("classic", t("Classic view"))
    } else {
        view("new", t("Try the new view"))
    };
    let older = if feed.more {
        format!(
            "<p class=\"older\"><a href=\"{here}?turns={}\">{}</a></p>",
            turns.saturating_mul(3).min(500),
            t("Show earlier messages")
        )
    } else {
        String::new()
    };
    let head = format!(
        "<div class=\"page-head\"><div><p class=\"crumbs\"><a href=\"/space/{n}#{agent}-chats\">← {}</a></p>\
         <h1 class=\"chat-h\" id=\"chat-title\">{}</h1></div>\
         <div class=\"buttons\">{switch}{rename}{archive}{export}<code class=\"hint\">{}</code></div></div>",
        esc(name),
        esc(if feed.title.is_empty() { t("New chat") } else { feed.title.as_str() }),
        esc(crate::codex::short_id(id)),
    );
    let state = codex_state_html(c, &n, id, &feed);
    let body = if new_view {
        format!(
            "<div class=\"aui-page\" data-here=\"{here}\" data-csrf=\"{}\"{} data-placeholder=\"{}\">{head}\
             <noscript><p class=\"flash err\">{}</p></noscript><div id=\"aui\"></div>\
             <div id=\"chat-state\">{state}</div><div id=\"chat-foot\">{composer}</div></div>{}",
            esc(&c.csrf),
            if may && c.chat { " data-may=\"1\"" } else { "" },
            esc(&tr!("Message {agent}", agent = who)),
            t("The new view needs JavaScript."),
            chat_script(),
        )
    } else {
        format!(
        "<div class=\"codex-page\" data-feed=\"{here}/feed?turns={turns}\" data-version=\"{}\" data-csrf=\"{}\">\
         {head}{older}<div class=\"chat-log\" id=\"chat-log\" aria-live=\"polite\" translate=\"no\">{}</div>\
         <div id=\"chat-state\">{}</div>{composer}</div>",
        feed.version,
        esc(&c.csrf),
        codex_items_html(&n, agent, &feed.items),
        state,
    )
    };
    let title = if feed.title.is_empty() {
        t("Chat").to_string()
    } else {
        feed.title.clone()
    };
    Reply::Html(200, page(c, &title, &body, flash))
}

/// What the address of a file of the hub's own ends in: it changes when
/// the file does, so a browser may keep the file and never ask again.
fn stamp(body: &str) -> String {
    let h = body.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{:08x}", h as u32)
}

/// The stamps of the style sheet, the script and the logo.
fn stamps() -> &'static (String, String, String) {
    static S: std::sync::OnceLock<(String, String, String)> = std::sync::OnceLock::new();
    S.get_or_init(|| (stamp(CSS), stamp(JS), stamp(LOGO_FILE)))
}

/// The new view's script, under an address that changes when it does.
fn chat_script() -> String {
    format!(
        "<script src=\"/static/chat.js?v={VERSION}-{}\" defer></script>",
        CHAT_JS.len()
    )
}

/// What the new view (web/chat.jsx) draws a chat's messages from: the items
/// as they are, their files by name, with a picture's address.
fn codex_items_json(n: &str, agent: &str, items: &[crate::codex::Item]) -> serde_json::Value {
    let files = |it: &crate::codex::Item| -> Vec<serde_json::Value> {
        it.files
            .iter()
            .map(|f| {
                let name = crate::codex::shown_name(f);
                match crate::codex::picture_of(f) {
                    Some(p) => serde_json::json!({
                        "name": name,
                        "picture": format!(
                            "/space/{n}/picture/{}/{}", url_encode(agent), url_encode(p)
                        ),
                    }),
                    None => serde_json::json!({ "name": name }),
                }
            })
            .collect()
    };
    items
        .iter()
        .map(|it| {
            let mut v = serde_json::to_value(it).unwrap_or_default();
            if !it.files.is_empty() {
                v["files"] = files(it).into();
            }
            v
        })
        .collect()
}

fn codex_feed(
    c: &Ctx,
    name: &str,
    agent: &str,
    id: &str,
    query: &HashMap<String, String>,
) -> Reply {
    if !crate::codex::id_ok(id) {
        return Reply::Json(404, "{\"error\":\"no such chat\"}".into());
    }
    let since = query.get("since").and_then(|v| v.parse().ok()).unwrap_or(0);
    let turns = query
        .get("turns")
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    match get::<crate::codex::Feed>(
        c,
        Op::CodexFeed {
            name: name.into(),
            agent: Some(agent.into()),
            id: id.into(),
            since,
            turns,
        },
    ) {
        Ok(f) if f.same => Reply::Json(
            200,
            serde_json::json!({"same": true, "version": f.version}).to_string(),
        ),
        Ok(f) => {
            let n = url_encode(name);
            let mut v = serde_json::json!({
                "version": f.version,
                "state_html": codex_state_html(c, &n, id, &f),
                "state": f.state,
                "title": f.title,
                "model": f.model,
                "effort": f.effort,
            });
            if query.get("view").is_some_and(|v| v == "new") {
                v["items"] = codex_items_json(&n, &f.agent, &f.items);
                v["more"] = f.more.into();
            } else {
                v["html"] = codex_items_html(&n, &f.agent, &f.items).into();
            }
            Reply::Json(200, v.to_string())
        }
        Err(e) => Reply::Json(400, serde_json::json!({ "error": e }).to_string()),
    }
}

fn codex_post(
    c: &Ctx,
    name: &str,
    agent: &str,
    id: &str,
    action: &str,
    form: &HashMap<String, String>,
) -> Reply {
    if !crate::codex::id_ok(id) {
        return Reply::Json(404, "{\"error\":\"no such chat\"}".into());
    }
    let n = url_encode(name);
    let here = format!("/space/{n}/{agent}/{id}");
    let js = f(form, "js") == "1";
    let answer = |r: std::result::Result<serde_json::Value, String>, ok: &str, to: &str| -> Reply {
        if js {
            match r {
                Ok(v) => Reply::Json(200, serde_json::json!({ "ok": ok, "data": v }).to_string()),
                Err(e) => Reply::Json(400, serde_json::json!({ "error": e }).to_string()),
            }
        } else {
            back(to, r.map(|_| ok.to_string()))
        }
    };
    match action {
        "unlock" => unlock(c, form, &here),
        // For this browser, all its Codex and Antigravity chats.
        "view" => {
            let view = match f(form, "view") {
                "new" => "new; Max-Age=31536000",
                _ => "; Max-Age=0",
            };
            Reply::Redirect(
                here,
                Some(format!(
                    "{VIEW_COOKIE}={view}; HttpOnly; SameSite=Strict; Path=/"
                )),
            )
        }
        "send" => {
            let r = get::<bool>(
                c,
                Op::CodexSend {
                    name: name.into(),
                    agent: Some(agent.into()),
                    id: id.into(),
                    text: f(form, "text").into(),
                    with: codex_with(form),
                },
            );
            let said = if r == Ok(true) {
                t("queued")
            } else {
                t("sent")
            };
            answer(r.map(serde_json::Value::from), said, &here)
        }
        "resume" => answer(
            get(
                c,
                Op::CodexResume {
                    name: name.into(),
                    agent: Some(agent.into()),
                    id: id.into(),
                },
            ),
            t("sent"),
            &here,
        ),
        "unqueue" => answer(
            get(
                c,
                Op::CodexUnqueue {
                    name: name.into(),
                    agent: Some(agent.into()),
                    id: id.into(),
                    key: f(form, "key").parse().unwrap_or(0),
                },
            ),
            t("Removed"),
            &here,
        ),
        "upload" => answer(
            get(
                c,
                Op::CodexUpload {
                    name: name.into(),
                    agent: Some(agent.into()),
                    filename: f(form, "filename").into(),
                    data: f(form, "data").into(),
                },
            ),
            t("saved"),
            &here,
        ),
        "stop" => answer(
            get(
                c,
                Op::CodexStop {
                    name: name.into(),
                    agent: Some(agent.into()),
                    id: id.into(),
                },
            ),
            t("stopped"),
            &here,
        ),
        "answer" => {
            // Questions: q-ID is the option picked, q-ID-other a free answer
            // (which wins when given).
            let mut answers = std::collections::BTreeMap::new();
            for (k, v) in form {
                if let Some(q) = k.strip_prefix("q-") {
                    if let Some(q) = q.strip_suffix("-other") {
                        if !v.trim().is_empty() {
                            answers.insert(q.to_string(), v.trim().to_string());
                        }
                    } else {
                        answers.entry(q.to_string()).or_insert_with(|| v.clone());
                    }
                }
            }
            answer(
                get(
                    c,
                    Op::CodexAnswer {
                        name: name.into(),
                        agent: Some(agent.into()),
                        id: id.into(),
                        ask: f(form, "ask").parse().unwrap_or(0),
                        decision: f(form, "decision").into(),
                        answers,
                    },
                ),
                t("answered"),
                &here,
            )
        }
        "move" => chat_moved(c, name, id, Some(agent), form, &here),
        "rename" => answer(
            get(
                c,
                Op::CodexRename {
                    name: name.into(),
                    agent: Some(agent.into()),
                    id: id.into(),
                    title: f(form, "title").into(),
                },
            ),
            t("renamed"),
            &here,
        ),
        "archive" => answer(
            get(
                c,
                Op::CodexArchive {
                    name: name.into(),
                    agent: Some(agent.into()),
                    id: id.into(),
                },
            ),
            t("archived"),
            &format!("/space/{n}#{agent}-chats"),
        ),
        // Back in the list, the chat opens; one that did not come back
        // is still among the archived.
        "unarchive" => {
            let r = get(
                c,
                Op::CodexUnarchive {
                    name: name.into(),
                    agent: Some(agent.into()),
                    id: id.into(),
                },
            );
            let to = if r.is_ok() {
                here.clone()
            } else {
                format!("/space/{n}?archived=1#{agent}-chats")
            };
            answer(r, t("brought back"), &to)
        }
        "delete" => answer(
            get(
                c,
                Op::CodexDelete {
                    name: name.into(),
                    agent: Some(agent.into()),
                    id: id.into(),
                },
            ),
            t("deleted"),
            &format!("/space/{n}#{agent}-chats"),
        ),
        _ => Reply::Json(404, "{\"error\":\"no such action\"}".into()),
    }
}

/// Unlocks this browser for chats (password and code), then goes to `to`.
fn unlock(c: &Ctx, form: &HashMap<String, String>, to: &str) -> Reply {
    match get::<serde_json::Value>(
        c,
        Op::ChatUnlock {
            password: f(form, "password").into(),
            code: f(form, "code").into(),
        },
    ) {
        Ok(v) => {
            let token = v["token"].as_str().unwrap_or("");
            let age = v["max_age"].as_u64().unwrap_or(24 * 3600);
            let sep = if to.contains('?') { '&' } else { '?' };
            Reply::Redirect(
                format!("{to}{sep}ok={}", url_encode(t("unlocked"))),
                Some(format!(
                    "{CHAT_COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={age}"
                )),
            )
        }
        Err(e) => back(to, Err(e)),
    }
}

/// Choosing the model and effort: two selects (`model`, `effort`) with
/// what Codex offers, the chat's own chosen. Each model's efforts ride on
/// its option, for the page's script to offer only those. Without a list
/// from Codex: the model's name. `live`: the chat page, where a change
/// takes effect with the next message.
fn codex_model_picker(
    models: &[crate::codex::Model],
    model: &str,
    effort: &str,
    live: bool,
) -> String {
    if models.is_empty() {
        return format!("<span class=\"hint\">{}</span>", esc(model));
    }
    let current = models
        .iter()
        .find(|m| m.id == model)
        .or_else(|| models.iter().find(|m| m.default))
        .or(models.first());
    let mut opts = String::new();
    if !model.is_empty() && !models.iter().any(|m| m.id == model) {
        opts.push_str(&format!(
            "<option value=\"{0}\" selected>{0}</option>",
            esc(model)
        ));
    }
    if !live {
        opts.push_str(&format!(
            "<option value=\"\">{}</option>",
            t("Default model")
        ));
    }
    for m in models {
        opts.push_str(&format!(
            "<option value=\"{}\" data-efforts=\"{}\" data-effort=\"{}\"{}>{}{}</option>",
            esc(&m.id),
            esc(&m.efforts.join("|")),
            esc(&m.default_effort),
            if live && current.is_some_and(|c| c.id == m.id) && (model.is_empty() || model == m.id)
            {
                " selected"
            } else {
                ""
            },
            esc(&m.name),
            if m.images {
                String::new()
            } else {
                format!(" {}", t("(no pictures)"))
            }
        ));
    }
    let efforts: Vec<String> = match current {
        Some(m) if live => m.efforts.clone(),
        _ => models
            .iter()
            .flat_map(|m| m.efforts.iter().cloned())
            .fold(Vec::new(), |mut v, e| {
                if !v.contains(&e) {
                    v.push(e);
                }
                v
            }),
    };
    let mut eopts = if live {
        String::new()
    } else {
        format!("<option value=\"\">{}</option>", t("Default effort"))
    };
    if live && !effort.is_empty() && !efforts.iter().any(|e| e == effort) {
        eopts.push_str(&format!(
            "<option value=\"{0}\" selected>{0}</option>",
            esc(effort)
        ));
    }
    for e in &efforts {
        eopts.push_str(&format!(
            "<option value=\"{0}\"{1}>{0}</option>",
            esc(e),
            if live && e == effort { " selected" } else { "" }
        ));
    }
    format!(
        "<div class=\"codex-model\"><label>{} <select name=\"model\" class=\"model-pick\">{opts}</select></label>\
         <label{}>{} <select name=\"effort\" class=\"effort-pick\">{eopts}</select></label>{}</div>",
        t("Model"),
        if efforts.is_empty() && effort.is_empty() { " hidden" } else { "" },
        t("Effort"),
        if live {
            format!(
                "<span class=\"hint model-note\" hidden>{}</span>",
                t("from your next message")
            )
        } else {
            String::new()
        }
    )
}

/// The files (one path a line), model and effort sent with a message.
fn codex_with(form: &HashMap<String, String>) -> crate::codex::With {
    crate::codex::With {
        files: f(form, "files")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect(),
        model: f(form, "model").trim().into(),
        effort: f(form, "effort").trim().into(),
    }
}

/// Starts a Codex chat and opens it.
fn codex_new(c: &Ctx, name: &str, form: &HashMap<String, String>) -> Reply {
    let n = url_encode(name);
    // Forms from before a space could have several say none: Codex's.
    let agent = match f(form, "agent") {
        a if agent_ok(a) => a,
        _ => crate::config::CODEX,
    };
    match get::<String>(
        c,
        Op::CodexNew {
            name: name.into(),
            agent: Some(agent.into()),
            text: f(form, "text").into(),
            with: codex_with(form),
            title: f(form, "title").trim().into(),
        },
    ) {
        Ok(id) if crate::codex::id_ok(&id) => {
            Reply::Redirect(format!("/space/{n}/{agent}/{id}"), None)
        }
        Ok(_) => back(
            &format!("/space/{n}#{agent}-chats"),
            Err(t("the agent did not start a chat").into()),
        ),
        Err(e) => back(&format!("/space/{n}#{agent}-chats"), Err(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_goes_back_to_pages_of_this_site_only() {
        for (next, to) in [
            ("/space/fig/antigravity/s-1", "/space/fig/antigravity/s-1"),
            (
                "/space/fig?err=no&turns=9#chats",
                "/space/fig?turns=9#chats",
            ),
            ("/space/fig?ok=sent", "/space/fig"),
            ("", "/"),
            ("//evil.example/x", "/"),
            ("/\\evil.example", "/"),
            ("https://evil.example/", "/"),
            ("/a\r\nSet-Cookie: x=1", "/"),
            ("/login?next=/x", "/"),
            ("/logout", "/"),
        ] {
            assert_eq!(next_page(next), to, "{next:?}");
        }
        assert_eq!(login_url("/", None), "/login");
        assert_eq!(
            login_url("/space/fig?a=b", Some("no")),
            "/login?err=no&next=%2Fspace%2Ffig%3Fa%3Db"
        );
        let none = HashMap::new();
        assert_eq!(
            page_of("GET", "/space/a/codex/i/feed", &none),
            "/space/a/codex/i"
        );
        assert_eq!(
            page_of("POST", "/space/a/chat/i/send", &none),
            "/space/a/chat/i"
        );
        assert_eq!(page_of("POST", "/space/a/start", &none), "/space/a");
        assert_eq!(page_of("POST", "/logout", &none), "/");
        assert_eq!(page_of("GET", "/settings", &none), "/settings");
    }

    #[test]
    fn sent_pictures_show() {
        let files = [
            ".uploads/20261129-101500-a.png".to_string(),
            ".uploads/20261129-101500-b.txt".to_string(),
            "picture".to_string(),
        ];
        let h = sent_files_html("fig", "antigravity", &files);
        assert!(h.contains(
            "<img src=\"/space/fig/picture/antigravity/20261129-101500-a.png\" alt=\"a.png\">"
        ));
        assert!(h.contains("📎 b.txt") && h.contains("🖼 picture"));
        let h = claude_said_html(
            "fig",
            "look\n\n@.uploads/20261129-101500-a.png @.uploads/n.txt",
        );
        assert!(h.contains("/space/fig/picture/claude/20261129-101500-a.png"));
        assert!(
            h.contains("look") && h.contains("@.uploads/n.txt") && !h.contains("@.uploads/2026")
        );
    }

    #[test]
    fn a_page_has_its_title_and_a_plain_body() {
        let mut c = Ctx {
            token: None,
            client: None,
            csrf: String::new(),
            user: "me".into(),
            path: "/hosts".into(),
            passkey: false,
            session: String::new(),
            chat: false,
            admin: true,
            lang: crate::i18n::AUTO.into(),
        };
        let p = page(&c, "Machines", "<h1>x</h1>", &Flash::default());
        assert!(p.contains("<title>Machines · blackthorn</title>"), "{p}");
        assert!(p.contains("<body><header"), "{p}");
        c.passkey = true;
        let p = page(&c, "Machines", "", &Flash::default());
        assert!(p.contains("<body data-passkey=\"1\"><header"), "{p}");
    }

    #[test]
    fn model_names() {
        assert_eq!(model_label("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(model_label("claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(model_label("claude-3-5-sonnet-20241022"), "Sonnet 3.5");
        assert_eq!(model_label("opus[1m]"), "Opus");
        assert_eq!(model_button("", "", ""), "Default model");
        assert_eq!(
            model_button("claude-fable-5-2", "", "high"),
            "Fable 5.2 · high"
        );
    }

    #[test]
    fn messages_go_before_the_anchor() {
        let at = |r: Reply| match r {
            Reply::Redirect(to, _) => to,
            _ => panic!("not a redirect"),
        };
        assert_eq!(
            at(back("/space/a#chats", Ok("chat stopped".into()))),
            "/space/a?ok=chat%20stopped#chats"
        );
        assert_eq!(at(back("/settings", Err("no".into()))), "/settings?err=no");
        assert_eq!(at(back("/x?y=1#z", Ok("k".into()))), "/x?y=1&ok=k#z");
    }

    #[test]
    fn forms() {
        let f = parse_form("a=1&b=hello+world&c=%E2%9C%93&d=&e");
        assert_eq!(f["a"], "1");
        assert_eq!(f["b"], "hello world");
        assert_eq!(f["c"], "✓");
        assert_eq!(f["d"], "");
        assert_eq!(f["e"], "");
        assert!(parse_form("x=%ZZ").is_empty());
        assert!(parse_form("x=%4").is_empty());
    }
}
