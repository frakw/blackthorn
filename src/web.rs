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
use crate::i18n::{nt, t, t_dyn, tr, trt};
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

mod bridged;
mod chats;
mod claude_chat;
mod hosts;
mod login;
mod overview;
mod settings;
mod space;
mod space_post;
use bridged::*;
use chats::*;
use claude_chat::*;
use hosts::*;
use login::*;
use overview::*;
use settings::*;
use space::*;
use space_post::*;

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
        ("Content-Security-Policy", "default-src 'none'; img-src 'self' data:; style-src 'self'; script-src 'self'; connect-src 'self'; manifest-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"),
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
        // For a phone's home screen ("Add to Home Screen" makes the hub
        // an app of its own there): what it is called and how it opens,
        // and its icons (drawn from the logo by assets/icons.py).
        ("GET", "/static/app.webmanifest") => {
            return Reply::Asset("application/manifest+json", MANIFEST)
        }
        ("GET", "/static/icon-192.png") => return Reply::Picture("image/png", ICON_192.to_vec()),
        ("GET", "/static/icon-512.png") => return Reply::Picture("image/png", ICON_512.to_vec()),
        ("GET", "/static/apple-touch-icon.png") => {
            return Reply::Picture("image/png", ICON_APPLE.to_vec())
        }
        ("GET", "/login") => {
            // Logged in already: a login sent twice comes here with the
            // second one's error, though the first was taken.
            if logged_in(token, client) {
                return Reply::Redirect(next_page(f(query, "next")), None);
            }
            return login_page(query.get("err").map(|s| s.as_str()), f(query, "next"));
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
        // A sign-in in a terminal the hub shows.
        ("GET", ["space", _, "login"]) => sign_in_page(&c, &name, query, &flash),
        ("GET", ["space", _, "login", "screen"]) => {
            match get::<ops::LoginShown>(
                &c,
                Op::LoginScreen {
                    name: name.clone(),
                    agent: query.get("agent").cloned(),
                },
            ) {
                Ok(s) => Reply::Text(s.screen),
                Err(e) => Reply::Text(format!("({e})")),
            }
        }
        ("POST", ["space", _, action]) => space_post(&c, &name, action, form),
        // A chat, whichever agent's: /space/NAME/AGENT/chat/ID.
        ("GET", ["space", _, agent, "chat", id]) if chat_agent_ok(agent) => {
            if crate::agents::kind(agent) == crate::agents::CLAUDE {
                chat_page(&c, &name, id, &flash)
            } else {
                bridged_page(&c, &name, agent, id, query, &flash)
            }
        }
        ("GET", ["space", _, agent, "chat", id, "feed"]) if chat_agent_ok(agent) => {
            if crate::agents::kind(agent) == crate::agents::CLAUDE {
                chat_feed(&c, &name, id, query)
            } else {
                bridged_feed(&c, &name, agent, id, query)
            }
        }
        ("GET", ["space", _, agent, "chat", id, "export"]) if chat_agent_ok(agent) => {
            if crate::agents::kind(agent) == crate::agents::CLAUDE {
                chat_export(&c, &name, id, None, query)
            } else {
                chat_export(&c, &name, id, Some(agent), query)
            }
        }
        ("POST", ["space", _, agent, "chat", id, action]) if chat_agent_ok(agent) => {
            if crate::agents::kind(agent) == crate::agents::CLAUDE {
                chat_post(&c, &name, id, action, form)
            } else {
                bridged_post(&c, &name, agent, id, action, form)
            }
        }
        // Addresses from before v0.38 (/space/NAME/chat/ID for Claude's,
        // /space/NAME/AGENT/ID for the others): a chat's page goes to its
        // address of now; what a page still open asks for and sends is
        // answered as it was.
        ("GET", ["space", _, "chat", id]) => Reply::Redirect(
            with_query(
                format!("/space/{}/claude/chat/{}", url_encode(&name), url_encode(id)),
                query,
            ),
            None,
        ),
        ("GET", ["space", _, "chat", id, "feed"]) => chat_feed(&c, &name, id, query),
        ("GET", ["space", _, "chat", id, "export"]) => chat_export(&c, &name, id, None, query),
        ("POST", ["space", _, "chat", id, action]) => chat_post(&c, &name, id, action, form),
        ("GET", ["space", _, "picture", agent, file]) => chat_picture(&c, &name, agent, file),
        ("GET", ["space", _, agent, id, "export"]) if agent_ok(agent) => {
            chat_export(&c, &name, id, Some(agent), query)
        }
        ("GET", ["space", _, agent, id]) if agent_ok(agent) => Reply::Redirect(
            with_query(
                format!(
                    "/space/{}/{}/chat/{}",
                    url_encode(&name),
                    url_encode(agent),
                    url_encode(id)
                ),
                query,
            ),
            None,
        ),
        ("GET", ["space", _, agent, id, "feed"]) if agent_ok(agent) => {
            bridged_feed(&c, &name, agent, id, query)
        }
        ("POST", ["space", _, agent, id, action]) if agent_ok(agent) => {
            bridged_post(&c, &name, agent, id, action, form)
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
        ("POST", ["program", agent, "install"]) => back(
            &format!("/settings#{}", url_encode(agent)),
            get::<serde_json::Value>(
                &c,
                Op::ProgramInstall {
                    agent: agent.to_string(),
                    code: f(form, "code").into(),
                },
            )
            .map(|_| {
                tr!(
                    "installing {program}; this takes a minute or two",
                    program = crate::agents::built_in(agent).map_or(agent.to_string(), |a| a.product)
                )
            }),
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
            // "SPACE|AGENT": which of the space's agents of the kind.
            let mut form = form.clone();
            let chosen = f(&form, "space").to_string();
            let space = match chosen.split_once('|') {
                Some((s, a)) => {
                    form.insert("agent".into(), a.to_string());
                    s.to_string()
                }
                None => chosen,
            };
            if space.is_empty() {
                back("/chats", Err(t("choose a space").into()))
            } else if matches!(
                crate::agents::kind(f(&form, "agent")),
                "" | crate::config::CLAUDE
            ) {
                space_post(&c, &space, "chat-new", &form)
            } else {
                space_post(&c, &space, "codex-new", &form)
            }
        }
        _ => not_found(&c, &Flash::default()),
    }
}

/// An agent's name as it may stand in a path.
/// An agent's name in a chat's address: not a word that stands there for
/// something else.
fn chat_agent_ok(agent: &str) -> bool {
    agent_ok(agent) && !matches!(agent, "chat" | "picture" | "screen")
}

/// `path` with the request's query again.
fn with_query(path: String, query: &HashMap<String, String>) -> String {
    let mut q: Vec<String> = query
        .iter()
        .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
        .collect();
    if q.is_empty() {
        return path;
    }
    q.sort();
    format!("{path}?{}", q.join("&"))
}

fn agent_ok(agent: &str) -> bool {
    // With its account, for one of several of a kind: "claude.work".
    (1..=64).contains(&agent.len())
        && !agent.starts_with('.')
        && !agent.ends_with('.')
        && !agent.contains("..")
        && agent
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A picture sent with a message.
fn chat_picture(c: &Ctx, name: &str, agent: &str, file: &str) -> Reply {
    let file = url_decode(file).unwrap_or_default();
    let kind = crate::bridge::picture_type(&file);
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
            let name = esc(crate::bridge::shown_name(f));
            match crate::bridge::picture_of(f) {
                Some(p) => format!(
                    "<a class=\"sent-pic\" href=\"/space/{n}/picture/{a}/{p}\" target=\"_blank\" rel=\"noopener\" \
                     title=\"{name}\"><img src=\"/space/{n}/picture/{a}/{p}\" alt=\"{name}\"></a>",
                    a = url_encode(agent),
                    p = url_encode(p),
                ),
                None => format!(
                    "<span class=\"sent-file\">{}{name}</span>",
                    if crate::bridge::is_picture(f) || f == "picture" {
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
         <link rel=\"icon\" href=\"/static/logo.svg?v={logo}\" type=\"image/svg+xml\">\
         <link rel=\"manifest\" href=\"/static/app.webmanifest\">\
         <link rel=\"apple-touch-icon\" href=\"/static/apple-touch-icon.png\">\
         <meta name=\"apple-mobile-web-app-title\" content=\"blackthorn\">\
         <meta name=\"theme-color\" content=\"#f6f6f3\" media=\"(prefers-color-scheme: light)\">\
         <meta name=\"theme-color\" content=\"#121614\" media=\"(prefers-color-scheme: dark)\">\
         {head}{messages}\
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
const ICON_192: &[u8] = include_bytes!("../assets/icon-192.png");
const ICON_512: &[u8] = include_bytes!("../assets/icon-512.png");
const ICON_APPLE: &[u8] = include_bytes!("../assets/apple-touch-icon.png");
/// Opens at the map, in a window of its own (no address bar). The colours
/// are the light page's; a phone in the dark takes the page's own
/// theme-color once it is open.
const MANIFEST: &str = r##"{
  "name": "blackthorn",
  "short_name": "blackthorn",
  "start_url": "/",
  "scope": "/",
  "display": "standalone",
  "background_color": "#f6f6f3",
  "theme_color": "#f6f6f3",
  "icons": [
    {"src": "/static/icon-192.png", "sizes": "192x192", "type": "image/png", "purpose": "any maskable"},
    {"src": "/static/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any maskable"}
  ]
}
"##;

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
    let codex = crate::agents::kind(agent) != crate::config::CLAUDE;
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
        ["space", n, agent, "chat", id, _] => return format!("/space/{n}/{agent}/chat/{id}"),
        // A chat's page itself.
        ["space", _, _, "chat", _] => {}
        // (Addresses from before v0.38: /space/N/chat/ID, /space/N/AGENT/ID.)
        ["space", n, agent, id, _] if *agent != "picture" => {
            return format!("/space/{n}/{agent}/{id}")
        }
        ["space", n, "screen"] => return format!("/space/{n}"),
        ["space", n, "login", "screen"] => return format!("/space/{n}/login"),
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
        assert_eq!(
            page_of("POST", "/space/a/claude/chat/i/send", &none),
            "/space/a/claude/chat/i"
        );
        assert_eq!(
            page_of("GET", "/space/a/codex/chat/i/feed", &none),
            "/space/a/codex/chat/i"
        );
        assert_eq!(
            page_of("GET", "/space/a/codex/chat/i", &none),
            "/space/a/codex/chat/i"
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
