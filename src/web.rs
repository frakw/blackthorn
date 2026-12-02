//! `thorn _web`: the web UI. Runs as the unprivileged blackthorn-web user,
//! renders pages, and forwards every request to the root API with the
//! browser's session token. It holds no secrets and can do nothing the API
//! does not allow a logged-in user to do.
//!
//! Pages are plain HTML forms (they work without JavaScript); a small script
//! refreshes the map and the terminal view. Strict CSP, no inline script or
//! style, no third-party anything.

use crate::api::{self, Op, Request, Response};
use crate::http;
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
const COOKIE: &str = "bt_session";
/// Lets this browser type into chats (see Op::ChatUnlock).
const CHAT_COOKIE: &str = "bt_chat";

thread_local! {
    /// This request's User-Agent and chat-unlock token, sent along to the
    /// API with every call made for it.
    static META: std::cell::RefCell<(Option<String>, Option<String>)> =
        const { std::cell::RefCell::new((None, None)) };
    /// The language this request's pages are in (see i18n.rs).
    static LANG: std::cell::Cell<&'static str> = const { std::cell::Cell::new("en") };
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
    let lang = crate::i18n::pick(
        cookie_text(&req, crate::i18n::COOKIE).as_deref(),
        req.header("Accept-Language").next(),
    );
    LANG.with(|l| l.set(lang));
    let form = if method == "POST" {
        parse_form(&req.body)
    } else {
        HashMap::new()
    };

    let reply = route(method, path, &query, &form, token, client);
    let mut headers: Vec<(String, String)> = [
        ("Content-Security-Policy", "default-src 'none'; img-src 'self' data:; style-src 'self'; script-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"),
        ("X-Content-Type-Options", "nosniff"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Frame-Options", "DENY"),
        ("Cache-Control", "no-store"),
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
    http::Response {
        status,
        headers,
        body,
    }
}

/// A short plain cookie (a language code).
fn cookie_text(req: &http::Request, name: &str) -> Option<String> {
    req.header("Cookie")
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
        .filter(|v| v.len() <= 16 && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

fn cookie(req: &http::Request, name: &str) -> Option<String> {
    req.header("Cookie")
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
        .filter(|v| v.len() == 64 && v.chars().all(|c| c.is_ascii_hexdigit()))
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
        ("GET", "/static/logo.svg") => return Reply::Asset("image/svg+xml", LOGO_FILE),
        // The language of the pages, kept in a cookie; back where it was.
        ("GET", "/lang") => {
            let to = query
                .get("to")
                .and_then(|l| crate::i18n::known(l))
                .unwrap_or("en");
            let back = query
                .get("back")
                .filter(|b| {
                    b.starts_with('/')
                        && !b.starts_with("//")
                        && !b.chars().any(|c| c == '\\' || c.is_control())
                })
                .cloned()
                .unwrap_or_else(|| "/".into());
            return Reply::Redirect(
                back,
                Some(format!(
                    "{}={to}; Path=/; Max-Age=31536000; SameSite=Lax",
                    crate::i18n::COOKIE
                )),
            );
        }
        ("GET", "/login") => return login_page(query.get("err").map(|s| s.as_str())),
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
    };
    if c.token.is_none() {
        return Reply::Redirect("/login".into(), None);
    }
    match get::<serde_json::Value>(&c, Op::Whoami) {
        Ok(v) => {
            c.user = v["user"].as_str().unwrap_or("").to_string();
            c.csrf = v["csrf"].as_str().unwrap_or("").to_string();
            c.passkey = v["passkey"].as_bool().unwrap_or(false);
            c.session = v["session"].as_str().unwrap_or("").to_string();
            c.chat = v["chat"].as_bool().unwrap_or(false);
            c.admin = v["admin"].as_bool().unwrap_or(false);
        }
        Err(_) => return Reply::Redirect("/login".into(), Some(clear_cookie())),
    }
    if method == "POST" && !crate::webauth::same(f(form, "csrf"), &c.csrf) {
        return back("/", Err("stale form; reload the page and try again".into()));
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
                    format!(
                        "{} on {}: {}",
                        if a.state == "approved" {
                            "approved; it runs now"
                        } else {
                            "refused"
                        },
                        a.host,
                        a.cmd
                    )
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
                return back("/spaces", Err(format!("give the space a name ({NAME_RULES})")));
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
            match get::<ops::NewDone>(&c, Op::SpaceNew { space }) {
                Ok(d) => {
                    let mut m = format!("created {}", d.name);
                    for n in &d.notes {
                        m.push_str(&format!("; {n}"));
                    }
                    back(&format!("/space/{}", url_encode(&d.name)), Ok(m))
                }
                Err(e) => back("/spaces", Err(e)),
            }
        }
        ("GET", ["space", _]) => space_page(&c, &name, &flash),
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
        ("GET", ["space", _, "chat", id, "export"]) => chat_export(&c, &name, id, false, query),
        ("GET", ["space", _, "codex", id, "export"]) => chat_export(&c, &name, id, true, query),
        ("POST", ["space", _, "chat", id, action]) => chat_post(&c, &name, id, action, form),
        ("GET", ["space", _, "codex", id]) => codex_page(&c, &name, id, query, &flash),
        ("GET", ["space", _, "codex", id, "feed"]) => codex_feed(&c, &name, id, query),
        ("POST", ["space", _, "codex", id, action]) => codex_post(&c, &name, id, action, form),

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
                    Ok(format!(
                        "added {n}; install the key line below on it, then press Check"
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
                    "Recovery key",
                    &format!(
                        "<h1>The recovery key</h1><section class=\"card\"><p>Save it now, away from this hub: in a \
                         password manager, or on paper. <b>It is shown only this once</b> and not kept here.</p>\
                         <pre class=\"secret\">{}</pre><p class=\"hint\">After a break-in: on a new hub, \
                         <code>sudo thorn ca rotate --recovery-key FILE</code> makes a new hub CA and gets every machine \
                         to trust it instead of the old one.</p><p><a href=\"/settings#ca\">Done</a></p></section>",
                        esc(&key)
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
            .map(|_| "installing Claude Code; this takes a minute".into()),
        ),
        ("POST", ["antigravity", "install"]) => back(
            "/settings#antigravity",
            get::<serde_json::Value>(
                &c,
                Op::AntigravityInstall {
                    code: f(form, "code").into(),
                },
            )
            .map(|_| "installing Antigravity; this takes a minute or two".into()),
        ),
        ("POST", ["codex", "install"]) => back(
            "/settings#codex",
            get::<serde_json::Value>(
                &c,
                Op::CodexInstall {
                    code: f(form, "code").into(),
                },
            )
            .map(|_| "installing Codex; this takes a minute".into()),
        ),
        ("POST", ["tailscale", action]) => {
            let code = f(form, "code").to_string();
            let op = match *action {
                "install" => Op::TailscaleInstall { code },
                "up" => Op::TailscaleUp { code },
                "web-on" => Op::TailscaleWeb { on: true, code },
                "web-off" => Op::TailscaleWeb { on: false, code },
                _ => return back("/settings#tailscale", Err("unknown action".into())),
            };
            back("/settings#tailscale", get::<String>(&c, op))
        }
        ("POST", ["update", "check"]) => {
            let r = get::<ops::UpdateInfo>(&c, Op::UpdateCheck { refresh: true });
            back(
                "/settings#update",
                r.map(|u| match (u.error, u.newer, u.latest) {
                    (Some(e), _, _) => format!("could not check: {e}"),
                    (None, true, Some(t)) => format!("{t} is available"),
                    _ => "this is the latest release".into(),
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
                        "notifications off".into()
                    } else {
                        "saved; press Send a test to check".into()
                    }
                }),
            )
        }
        ("POST", ["notify", "test"]) => back(
            "/settings#notify",
            get::<serde_json::Value>(&c, Op::NotifyTest)
                .map(|_| "test sent; it should be on your phone".into()),
        ),

        ("POST", ["passkey", "begin"]) => passkey_begin(Some(&c), client, f(form, "purpose")),

        ("GET", ["account"]) => account_page(&c, &flash),
        ("POST", ["account", action]) => account_post(&c, action, form),

        ("GET", ["bridges"]) => Reply::Redirect("/spaces".into(), None),
        ("GET", ["chats"]) => chats_page(&c, &flash),
        ("POST", ["chats"]) => {
            let space = f(form, "space").to_string();
            if space.is_empty() {
                back("/chats", Err("choose a space".into()))
            } else if f(form, "agent") == "codex" {
                space_post(&c, &space, "codex-new", form)
            } else {
                space_post(&c, &space, "chat-new", form)
            }
        }
        _ => Reply::Html(
            404,
            page(&c, "Not found", "<h1>Not found</h1>", &Flash::default()),
        ),
    }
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
    ("/", "Map"),
    ("/hosts", "Machines"),
    ("/spaces", "Spaces"),
    ("/chats", "Chats"),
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
                    "<a href=\"{href}\"{}>{label}</a>",
                    if *href == here {
                        " class=\"on\" aria-current=\"page\""
                    } else {
                        ""
                    }
                )
            })
            .collect();
        // Root commands waiting for this account.
        let waiting = get::<Vec<crate::asks::Ask>>(c, Op::AskList { all: false })
            .map(|v| v.len())
            .unwrap_or(0);
        let links = format!(
            "{links}<a href=\"/approvals\"{}>Approvals{}</a>",
            if here == "/approvals" {
                " class=\"on\" aria-current=\"page\""
            } else {
                ""
            },
            if waiting > 0 {
                format!(" <span class=\"count\">{waiting}</span>")
            } else {
                String::new()
            }
        );
        format!(
            "<nav class=\"menu\">{links}</nav><div class=\"me\">{}<a href=\"/account\"{}>{}</a>\
             <form method=\"post\" action=\"/logout\" class=\"inline\">{}<button class=\"link\">Log out</button></form></div>",
            if c.admin {
                format!(
                    "<a href=\"/settings\"{}>Settings</a>",
                    if here == "/settings" {
                        " class=\"on\" aria-current=\"page\""
                    } else {
                        ""
                    }
                )
            } else {
                String::new()
            },
            if here == "/account" { " class=\"on\"" } else { "" },
            esc(&c.user),
            csrf(c)
        )
    };
    let lang = LANG.with(|l| l.get());
    let langs: String = crate::i18n::LANGS
        .iter()
        .map(|(code, label)| {
            if *code == lang {
                format!("<b lang=\"{code}\">{label}</b>")
            } else {
                format!(
                    "<a href=\"/lang?to={code}&amp;back={}\" lang=\"{code}\" hreflang=\"{code}\">{label}</a>",
                    url_encode(&c.path)
                )
            }
        })
        .collect();
    let out = format!(
        "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{} · blackthorn</title><link rel=\"stylesheet\" href=\"/static/app.css\">\
         <link rel=\"icon\" href=\"/static/logo.svg\" type=\"image/svg+xml\">{head}\
         <script src=\"/static/app.js\" defer></script></head><body{}>\
         <header class=\"top\"><div class=\"bar\"><a class=\"brand\" href=\"/\">{LOGO}blackthorn</a>\
         <span class=\"version\" title=\"blackthorn version\">v{VERSION}</span></div>{nav}</header>\
         <main>{fl}{body}</main><footer class=\"langs\" translate=\"no\" aria-label=\"Language\">{langs}</footer>\
         </body></html>",
        esc(title),
        if c.passkey { " data-passkey=\"1\"" } else { "" },
    );
    if lang == "en" {
        out
    } else {
        crate::i18n::html(lang, &out)
    }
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

fn code_field() -> &'static str {
    "<label>Authenticator code <input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" \
     pattern=\"[0-9]{6}\" maxlength=\"6\" required class=\"code\"></label>"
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
/// `field` is the form field the new name goes in; `hidden` adds fields;
/// `note` (HTML) goes under the name.
fn rename_dialog(
    c: &Ctx,
    action: &str,
    what: &str,
    field: &str,
    current: &str,
    hidden: &str,
    note: &str,
) -> String {
    format!(
        "<details class=\"pop\"><summary class=\"btn\">Rename</summary>\
         <form method=\"post\" action=\"{}\" class=\"stack pop-body\" role=\"dialog\" aria-label=\"Rename {}\">{}{hidden}\
         <h2>Rename {}</h2><label>New name <input name=\"{field}\" value=\"{}\" required maxlength=\"100\" \
         autocomplete=\"off\" spellcheck=\"false\"></label>{note}{}\
         <div class=\"buttons\"><button class=\"primary\">Save</button>\
         <button type=\"button\" class=\"link\" data-close hidden>Cancel</button></div></form></details>",
        esc(action),
        esc(what),
        csrf(c),
        esc(what),
        esc(current),
        code_field()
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
         <button type=\"button\" class=\"link\" data-close hidden>Cancel</button></div></form></details>",
        esc(label),
        esc(action),
        esc(title),
        csrf(c),
        esc(title),
        esc(submit)
    )
}

/// The fields of a new chat, the same for every agent: its name, then its
/// first message. An agent behind the hub's bridge (Codex, Antigravity) starts
/// a chat with one; Claude's is optional, and offered only where this
/// browser may type into chats. `agent` empty: whichever the space runs.
fn new_chat_fields(agent: &str, message: bool) -> String {
    let codex = agent != crate::config::CLAUDE;
    let who = if agent.is_empty() {
        "the agent".to_string()
    } else {
        crate::config::agent_title(agent)
    };
    let mut out = format!(
        "<label>Name <input name=\"title\" maxlength=\"100\" autocomplete=\"off\" \
         placeholder=\"optional: {who} names it otherwise\"></label>"
    );
    if message {
        out.push_str(&format!(
            "<label>Message <textarea name=\"text\" rows=\"3\"{}></textarea></label>",
            if codex {
                format!(" required placeholder=\"What should {} do?\"", esc(&who))
            } else {
                " placeholder=\"optional: what Claude should do first\"".to_string()
            }
        ));
    }
    out
}

/// Text with a Copy button (the button appears only with the script).
fn copyable(id: &str, text: &str) -> String {
    format!(
        "<div class=\"copyable\"><pre class=\"wrap\" id=\"{id}\">{}</pre>\
         <button type=\"button\" class=\"copy\" data-copy=\"{id}\" hidden>Copy</button></div>",
        esc(text)
    )
}

fn ago(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

fn login_page(err: Option<&str>) -> Reply {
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
    };
    let passkey = if https() {
        "<div class=\"passkey-login\" hidden><button type=\"button\" class=\"primary\" data-passkey-login>Log in with a passkey</button>\
         <p class=\"hint\">or with your password and authenticator code:</p></div>\
         <form method=\"post\" action=\"/login/passkey\" id=\"passkey-login\" hidden><input type=\"hidden\" name=\"answer\"></form>"
    } else {
        ""
    };
    let body = format!("<section class=\"card narrow\"><h1>Log in</h1>{passkey}\
        <form method=\"post\" action=\"/login\" class=\"stack\">\
        <label>Account <input name=\"user\" autocomplete=\"username\" required autofocus></label>\
        <label>Password <input name=\"password\" type=\"password\" autocomplete=\"current-password\" required></label>\
        <label>Authenticator code <input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" required class=\"code\"></label>\
        <button class=\"primary\">Log in</button>\
        <p class=\"hint\">Lost your phone? A recovery code works in place of the authenticator code.</p>\
        <p class=\"hint\">No account yet? On the hub, run <code>sudo thorn web user add &lt;name&gt;</code>.</p>\
        </form></section>");
    let flash = Flash {
        ok: None,
        err: err.map(String::from),
    };
    Reply::Html(200, page(&c, "Log in", &body, &flash))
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
        Err(_) => return Reply::Redirect("/login?err=no%20passkey%20answer".into(), None),
    };
    login_reply(api::call(&request(
        None,
        None,
        client,
        Op::PasskeyLogin { answer },
    )))
}

fn login_post(form: &HashMap<String, String>, client: Option<IpAddr>) -> Reply {
    login_reply(api::call(&request(
        None,
        None,
        client,
        Op::Login {
            user: f(form, "user").into(),
            password: f(form, "password").into(),
            code: f(form, "code").into(),
        },
    )))
}

fn login_reply(r: Result<Response>) -> Reply {
    match r {
        Ok(r) if r.ok => {
            let token = r.data["token"].as_str().unwrap_or("").to_string();
            let age = r.data["max_age"].as_u64().unwrap_or(24 * 3600);
            Reply::Redirect(
                "/".into(),
                Some(format!(
                    "{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={age}"
                )),
            )
        }
        Ok(r) => Reply::Redirect(
            format!(
                "/login?err={}",
                url_encode(&r.error.unwrap_or_else(|| "failed".into()))
            ),
            None,
        ),
        Err(e) => Reply::Redirect(
            format!("/login?err={}", url_encode(&format!("{e:#}"))),
            None,
        ),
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
        bad.push("the firewall is NOT loaded: run <code>sudo thorn apply</code>".into());
    }
    if hub.timer != "active" {
        bad.push(format!(
            "the block timer is {}: blocks and root time will not expire",
            esc(&hub.timer)
        ));
    }
    let runs_claude = o
        .spaces
        .iter()
        .any(|s| s.agents.iter().any(|a| a.agent == crate::config::CLAUDE));
    if hub.claude_version.is_none() && runs_claude {
        bad.push(
            "Claude Code is not installed: install it under <a href=\"/settings#claude\">Settings</a>".into(),
        );
    }
    if hub.admin_from.is_empty() {
        bad.push(
            "admin from anywhere: anything that reaches the hub may try to log in. \
             <a href=\"/settings#inbound.admin_from\">List your devices</a>"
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
    if hub.memory_available_mb.is_some_and(|m| m <= 300) {
        bad.push(format!(
            "low memory: {} MB free",
            hub.memory_available_mb.unwrap_or(0)
        ));
    }
    let facts = format!(
        "<dl class=\"facts\"><dt>Firewall</dt><dd>{}</dd><dt>Block timer</dt><dd>{}</dd><dt>Claude Code</dt><dd>{}</dd>\
         <dt>Admin from</dt><dd>{}</dd><dt>Refused inbound</dt><dd>{} address(es)</dd><dt>Memory free</dt><dd>{}</dd></dl>",
        if hub.firewall_loaded { "on" } else { "NOT LOADED" },
        esc(&hub.timer),
        esc(hub.claude_version.as_deref().unwrap_or("missing")),
        if hub.admin_from.is_empty() {
            "anywhere".to_string()
        } else {
            esc(&hub.admin_from.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", "))
        },
        hub.denied_inbound.len(),
        hub.memory_available_mb.map(|m| format!("{m} MB")).unwrap_or_else(|| "-".into()),
    );
    if bad.is_empty() {
        format!(
            "<details class=\"health ok\"><summary><span class=\"dot ok\"></span>All hub checks pass</summary>{facts}</details>"
        )
    } else {
        format!(
            "<details class=\"health bad\" open><summary><span class=\"dot bad\"></span>{} hub check(s) need you</summary>\
             <ul>{}</ul>{facts}</details>",
            bad.len(),
            bad.iter().map(|b| format!("<li>{b}</li>")).collect::<String>()
        )
    }
}

fn map_page(c: &Ctx, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, "Map", flash) {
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
                esc(&s.state)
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
            "<section class=\"card attention\"><h2>Needs attention</h2><ul>{}</ul></section>",
            attention.join("")
        ));
    }
    b.push_str(&format!(
        "<section class=\"card graph-card\"><div class=\"graph-tools\" hidden>\
         <button type=\"button\" data-map=\"in\" title=\"Zoom in\">+</button>\
         <button type=\"button\" data-map=\"out\" title=\"Zoom out\">−</button>\
         <button type=\"button\" data-map=\"fit\">Fit</button>\
         <button type=\"button\" data-map=\"reset\" title=\"Put every box back where it started\">Reset layout</button>\
         <span class=\"hint\">Drag boxes to arrange them; drag the background to pan.</span></div>\
         <div class=\"graph-wrap\" id=\"map\" data-refresh=\"/map.svg\">{}</div>\
         <p class=\"legend\"><span class=\"dot ok\"></span>running <span class=\"dot warn\"></span>needs \
         login <span class=\"dot idle\"></span>stopped <span class=\"dot bad\"></span>failed \
         <span class=\"swatch ro\"></span>read-only login <span class=\"swatch user\"></span>user login \
         <span class=\"swatch admin\"></span>root \
         <span class=\"swatch cut\"></span>blocked (a machine you cut off) \
         <span class=\"swatch uses\"></span>a service it uses \
         <span>Arrows point the way commands go: from you, through the Claude app or the hub, to a space, to its \
         machine. Every connection is opened from the left end except Claude's Remote Control, which the space \
         keeps open out to the Claude app; machines never connect back to the hub. Frames are a company's cloud, this hub, \
         and your networks.</span></p></section>",
        map::svg(&o)
    ));
    Reply::Html(200, page(c, "Map", &b, flash))
}

/// Where the space is reached from: the Claude app (Claude's Remote
/// Control), the Codex app (Codex's), the hub's chats, or only a terminal.
fn reach_badge(s: &SpaceView) -> String {
    let mut b = Vec::new();
    if s.has(crate::config::CLAUDE) {
        b.push(if s.remote_control {
            "<span class=\"badge\" title=\"Claude's Remote Control is on\">Claude app</span>"
        } else {
            "<span class=\"badge local\">local only</span>"
        });
    }
    if s.codex_remote {
        b.push("<span class=\"badge\" title=\"Codex's Remote Control is on\">Codex app</span>");
    } else if s.bridged.is_some() {
        b.push("<span class=\"badge\">chats on the hub</span>");
    }
    if b.is_empty() {
        b.push("<span class=\"badge\">terminal</span>");
    }
    b.join(" ")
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
                format!("{label} ({})", esc(&a.state))
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn space_controls(c: &Ctx, s: &SpaceView) -> String {
    let n = url_encode(&s.name);
    let revoke = if s.rooted() {
        format!(
            "<form method=\"post\" action=\"/space/{n}/root-off\" class=\"inline\" data-confirm=\"Take root back from {}? \
             What it runs as root now is cut off.\">{}<input type=\"hidden\" name=\"host\" value=\"*\">\
             <button>Take root back</button></form>",
            esc(&s.name),
            csrf(c)
        )
    } else {
        String::new()
    };
    if s.state == "needs login" {
        return format!("<a class=\"btn primary\" href=\"/space/{n}#login\">Sign in</a>{revoke}");
    }
    if s.state == "running" {
        format!(
            "{}{}{revoke}",
            button(c, &format!("/space/{n}/restart"), "Restart", "", ""),
            button(c, &format!("/space/{n}/stop"), "Stop", "", "")
        )
    } else {
        format!(
            "{}{revoke}",
            button(c, &format!("/space/{n}/start"), "Start", "primary", "")
        )
    }
}

/// How far a space goes on one of its machines now, as a badge:
/// read-only, user, root (with the time it has left).
fn machine_badge(m: &MachineView) -> String {
    use crate::state::Tier;
    match (m.tier, m.root.as_ref().and_then(|r| r.until)) {
        (Tier::ReadOnly, _) => "<span class=\"badge ro\">read-only</span>".into(),
        (Tier::User, _) if m.root.as_ref().is_some_and(|r| r.ask) => {
            "<span class=\"badge user\">user · root on approval</span>".into()
        }
        (Tier::User, _) => "<span class=\"badge user\">user</span>".into(),
        (Tier::Root, Some(u)) => format!(
            "<span class=\"badge admin\">root · {} left</span>",
            esc(&crate::ops::describe_left(u, crate::state::now()))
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
        "<option value=\"ask\">on approval: each command waits for you</option>"
    } else {
        ""
    };
    format!(
        "<label>For <select name=\"root_for\">{o}<option value=\"custom\">custom…</option>\
         <option value=\"forever\">until taken back</option>{ask}</select></label>\
         <label class=\"root-hours\">Custom: hours (1–72) <input name=\"root_hours\" type=\"number\" min=\"1\" max=\"72\" \
         step=\"1\" placeholder=\"36\"></label>"
    )
}

/// A link symbol before a machine's name: green when the space reaches
/// it now, grey when not, with why in its title.
fn link_icon(s: &MachineView) -> String {
    let (class, word) = if s.linked {
        ("ok", "connected")
    } else {
        ("off", "not connected")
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
        .map(|n| format!(" · {n} Claude chat(s) today"))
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
        esc(&s.state),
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
                "needs login" => format!("<a class=\"btn\" href=\"/space/{n}#login\">Sign in</a>"),
                "running" => format!(
                    "{}{}",
                    button(c, &format!("/space/{n}/restart"), "Restart", "", &hidden),
                    button(c, &format!("/space/{n}/stop"), "Stop", "", &hidden)
                ),
                _ => button(c, &format!("/space/{n}/start"), "Start", "primary", &hidden),
            };
            let remove = if several {
                pop_dialog(
                    c,
                    &format!("/space/{n}/agent-rm"),
                    "Remove",
                    "danger",
                    &format!("Remove {} from {}", a.agent, s.name),
                    &format!(
                        "{hidden}<p>{} stops and its user here goes. Its sign-in and chats are archived on \
                         the hub unless you delete them.</p><label class=\"check\"><input type=\"checkbox\" \
                         name=\"purge\"> Also delete its files</label>{}",
                        esc(&a.agent),
                        code_field()
                    ),
                    "Remove",
                )
            } else {
                String::new()
            };
            format!(
                "<li><span class=\"dot {}\"></span><b>{}</b> <span class=\"hint\">{}{}</span>\
                 <div class=\"buttons\">{control}{remove}</div></li>",
                map::state_class(&a.state),
                esc(&crate::space_cmd::agent_label(&a.agent, s.mode)),
                esc(&a.state),
                a.memory_mb.map(|m| format!(" · {m} MB")).unwrap_or_default(),
            )
        })
        .collect();
    let more: Vec<&String> = available.iter().filter(|a| !s.has(a)).collect();
    let add = if more.is_empty() {
        String::new()
    } else {
        format!(
            "<form method=\"post\" action=\"/space/{n}/agent-add\" class=\"stack\">{}\
             <div class=\"fields\"><label>Add <select name=\"add\">{}</select></label>{}</div>\
             <p class=\"hint\">It runs as a user of its own here (it cannot read the others' sign-in or chats), \
             and may do on the space's machines what the space may.</p><div><button>Add agent</button></div></form>",
            csrf(c),
            more.iter()
                .map(|a| format!("<option>{}</option>", esc(a)))
                .collect::<String>(),
            code_field()
        )
    };
    format!(
        "<section class=\"card\" id=\"agents\"><h2>Agents</h2><ul class=\"agents\">{rows}</ul>{add}</section>"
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
    "1–32 characters: lowercase letters, digits and '-', starting with a letter";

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
    let root = choice("root", "<b>root</b>: can change anything there");
    let ask = choice(
        "ask",
        "<b>user, root on approval</b>: each command it wants as root waits for you",
    );
    let user = choice(
        "user",
        "<b>user</b>: its own files in /srv/&lt;space&gt; and its own containers",
    );
    let ro = choice(
        "read-only",
        "<b>read-only</b>: reads logs and container status; changes nothing",
    );
    let limits = first.and_then(|h| h.limits.clone()).unwrap_or_default();
    // Options of each agent, shown while it is ticked.
    let opts: String = o
        .agents
        .iter()
        .map(|a| {
            let claude = a == crate::config::CLAUDE;
            let title = match a.as_str() {
                crate::config::CLAUDE => "Claude Code options".to_string(),
                crate::config::CODEX => "Codex options".to_string(),
                crate::config::ANTIGRAVITY => "Antigravity options".to_string(),
                other => format!("{other} options"),
            };
            let only_claude = if claude {
                "<label>Remote Control name, as the Claude app lists it <input name=\"rc_name\" \
                 placeholder=\"machine-space\" pattern=\"[A-Za-z0-9_\\-][A-Za-z0-9_.\\-]*\" maxlength=\"64\"></label>\
                 <label class=\"check\"><input type=\"checkbox\" name=\"single\"> One conversation, also typed into \
                 on the terminal</label>\
                 <label class=\"check\"><input type=\"checkbox\" name=\"local\"> No Remote Control: not in the \
                 Claude app, only from this hub</label>"
            } else {
                ""
            };
            format!(
                "<details class=\"more\" data-agent=\"{a}\"{}><summary>{title}</summary><div class=\"stack\">{only_claude}\
                 <label>Extra arguments <input name=\"args-{a}\" placeholder=\"{}\"></label></div></details>",
                if claude { "" } else { " hidden" },
                if claude { "--permission-mode acceptEdits" } else { "" },
                a = esc(a),
            )
        })
        .collect();
    let taken: Vec<&str> = o.spaces.iter().map(|s| s.name.as_str()).collect();
    format!(
        "<details class=\"card add\"{open}><summary>+ New space</summary>\
         <form method=\"post\" action=\"/spaces\" class=\"stack\" data-offers data-new-space>{csrf}\
         <div class=\"fields\"><label>Name <input name=\"name\" required pattern=\"{NAME_PATTERN}\" maxlength=\"32\" \
         autocomplete=\"off\" autocapitalize=\"none\" spellcheck=\"false\" placeholder=\"web-claude\" \
         title=\"{NAME_RULES}\" data-taken=\"{taken}\"><span class=\"t-bad\" data-name-taken hidden></span><span class=\"hint\">{NAME_RULES}. It is the space's \
         address here (/space/&lt;name&gt;) and its folder on the machines.</span></label>\
         <label>Machine <select name=\"host\">{hosts}</select></label></div>\
         <fieldset class=\"agent-pick\"><legend>Agents</legend>{agents}\
         <p class=\"hint\">Each runs as a user of its own on this hub (none reads another's sign-in or chats) \
         and works on the machines as the space does. More can be added later.</p></fieldset>\
         <fieldset class=\"login-pick\"><legend>Login on the machine</legend>\
         {root}<div class=\"fields sub\">{rootsel}<label>Then <select name=\"then\">\
         <option value=\"user\">user</option><option value=\"read-only\">read-only</option></select></label></div>\
         {ask}{user}{ro}<p class=\"hint\" data-limits{lim_hidden}>{lim}</p></fieldset>\
         {opts}<div><button class=\"primary\">Create space</button></div></form></details>",
        open = if o.spaces.is_empty() { " open" } else { "" },
        csrf = csrf(c),
        rootsel = root_select("8h", false),
        taken = esc(&taken.join(" ")),
        lim_hidden = if limits.is_empty() { " hidden" } else { "" },
        lim = esc(&limits),
    )
}

fn spaces_page(c: &Ctx, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, "Spaces", flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let mut b = String::from(
        "<h1>Spaces</h1><p class=\"hint\">A space is what AI agents may do on one or more machines: its logins \
         there, keys, firewall rules and secrets. Its agents (Claude, Codex) each run as a user of their own here, \
         with chats of their own. Add machines and agents to a space on its page.</p>",
    );
    if !c.admin {
        b.push_str("<p class=\"hint\">These are the spaces you own or that are shared with you. A hub admin makes new ones.</p>");
    } else if o.hosts.is_empty() {
        b.push_str("<p>Add a machine first, under <a href=\"/hosts\">Machines</a>.</p>");
    } else {
        b.push_str(&new_space_form(c, &o));
    }
    if o.spaces.is_empty() {
        b.push_str("<p>No spaces yet.</p>");
    } else {
        b.push_str("<div class=\"items\">");
        for s in &o.spaces {
            b.push_str(&space_card(c, s));
        }
        b.push_str("</div>");
    }
    Reply::Html(200, page(c, "Spaces", &b, flash))
}

fn space_page(c: &Ctx, name: &str, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, name, flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(s) = o.spaces.iter().find(|s| s.name == name) else {
        return Reply::Html(404, page(c, name, "<h1>No such space</h1>", flash));
    };
    let n = url_encode(&s.name);
    let claude = s.has(crate::config::CLAUDE);
    let codex = s.bridged.is_some();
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
            rename_dialog(c, &format!("/space/{n}/rename"), "space", "new", &s.name, "", "")
        } else {
            String::new()
        },
        machines_line(s),
        agents_meta(s),
        esc(&s.state),
        s.memory_mb.map(|m| format!(" · {m} MB")).unwrap_or_default(),
        reach_badge(s),
        if lvl < Level::Owner {
            format!(
                " <span class=\"badge\" title=\"owned by {}\">you may {lvl}</span>",
                esc(s.owner.as_deref().unwrap_or("the hub admins"))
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
        b.push_str(
            "<p class=\"flash err\">This space has root and skips permission prompts (its arguments include auto or \
             bypass permission mode): its agent changes the machine without asking. Take root back when it is \
             not needed, or drop those arguments.</p>",
        );
    }
    if s.reachable.is_empty() {
        b.push_str("<p class=\"t-bad\">It can reach no machine right now (blocked?).</p>");
    } else if s.reachable.len() > 1 {
        b.push_str(&format!(
            "<p class=\"hint\">Can reach now: {}</p>",
            esc(&s.reachable.join(", "))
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
        if a.agent == crate::config::CODEX {
            b.push_str(&format!(
                "<section class=\"card attention\" id=\"login\"><h2>Sign in to Codex</h2><p>Codex signs in once, \
                 either way.</p><h3>With a ChatGPT account</h3><p class=\"hint\">Start, open the page on any device and \
                 enter the code shown here. Device code sign-in must be allowed for your account or workspace (ChatGPT \
                 settings, Security).</p>{}<h3>With an OpenAI API key</h3><p class=\"hint\">Billed to the key's \
                 organization. Give the space a key of its own, with only the permissions Codex needs, so it can be \
                 revoked alone.</p><form method=\"post\" action=\"/space/{n}/login-key\" class=\"stack\">{}\
                 <label>API key <input name=\"key\" type=\"password\" required autocomplete=\"off\" spellcheck=\"false\"></label>\
                 <div><button>Sign in with the key</button></div></form></section>",
                button(c, &format!("/space/{n}/login"), "Start sign-in", "primary", &hidden),
                csrf(c)
            ));
        } else if a.agent == crate::config::ANTIGRAVITY {
            b.push_str(&format!(
                "<section class=\"card attention\" id=\"login\"><h2>Sign in to Antigravity</h2><p>Antigravity signs in once, \
                 either way.</p><h3>With a Google account</h3><p class=\"hint\">Start, open the Google page on any \
                 device, sign in, then paste the code it shows. Google's own terms apply: one account per person, not \
                 shared between people.</p>{}<h3>With a Gemini API key</h3><p class=\"hint\">\
                 From Google AI Studio; billed to its project, or within the free tier's limits. Give the space a key \
                 of its own, so it can be revoked alone.</p><form method=\"post\" action=\"/space/{n}/login-key\" \
                 class=\"stack\">{}<label>API key <input name=\"key\" type=\"password\" required autocomplete=\"off\" \
                 spellcheck=\"false\"></label><div><button>Sign in with the key</button></div></form></section>",
                button(c, &format!("/space/{n}/login"), "Start sign-in", "primary", &hidden),
                csrf(c)
            ));
        } else if a.agent == crate::config::CLAUDE {
            b.push_str(&format!(
                "<section class=\"card attention\" id=\"login\"><h2>Sign in to Claude</h2><p>Claude signs in once. \
                 Start, open the link on any device, then paste the code it shows.</p>{}</section>",
                button(c, &format!("/space/{n}/login"), "Start sign-in", "primary", &hidden)
            ));
        }
    }

    if claude {
        b.push_str(&chats_card(c, s));
    }
    if codex {
        b.push_str(&codex_chats_card(c, s));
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
        let is_codex = s.bridged.as_deref() == Some(a.agent.as_str());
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
            format!(
                "{} runs here behind the hub's bridge, which logs what happens; talk to it in the chats above.",
                esc(&crate::config::agent_title(&a.agent))
            )
        } else if a.agent != crate::config::CLAUDE {
            "The agent runs here.".to_string()
        } else if s.remote_control {
            format!(
                "Chats themselves are in the Claude app or claude.ai/code under <b>{}</b>.",
                esc(&s.rc_name)
            )
        } else {
            "Remote Control is off: this is the only way in, besides <code>sudo thorn attach</code> on the hub.".to_string()
        };
        let title = if several {
            format!("Terminal: {}", esc(&a.agent))
        } else {
            "Terminal".to_string()
        };
        b.push_str(&format!(
            "<section class=\"card\"><h2>{title}</h2><p class=\"hint\">What its terminal shows, refreshed every \
             few seconds. {where_chats}</p>\
             <pre class=\"screen\" data-src=\"/space/{n}/screen{q}\">…</pre>{}</section>",
            if can_use && !is_codex {
                format!(
                    "<form method=\"post\" action=\"/space/{n}/send\" class=\"send typing\">{}{hidden}<input name=\"text\" \
                     placeholder=\"type a line, Enter sends it\" autocomplete=\"off\"><button>Send</button></form>\
                     <div class=\"buttons keys\">{keys}</div>",
                    csrf(c)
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
                format!(
                    "Remote Control is on: Claude's chats are in the Claude app and on claude.ai/code under \
                     <b>{}</b>, through Anthropic (the space connects out, nothing connects in). Turned off, \
                     Claude becomes one conversation reached only from this hub.",
                    esc(&s.rc_name)
                ),
                "Turn Remote Control off",
                "off",
                "",
            )
        } else {
            (
                "Remote Control is off: Claude is one conversation, reached only from this hub (the \
                 terminal above, or <code>sudo thorn attach</code>). It does not show in the Claude app."
                    .to_string(),
                "Turn Remote Control on",
                "on",
                "primary",
            )
        };
        let dir = s
            .agent(crate::config::CLAUDE)
            .map(|a| a.dir.clone())
            .unwrap_or_default();
        let shown = if dir == s.rc_name {
            format!(
                "The Claude app lists it as <b>{}</b>, an environment named after its folder; \
                 each chat in it shows under the chat's own name. A new name makes a new \
                 environment: the old one stays in the app's list, offline, until Anthropic \
                 clears it (Claude Code has no way to remove it).",
                esc(&dir)
            )
        } else {
            format!(
                "The Claude app lists it as <b>{}</b> (its folder's name, from before v0.6). \
                 Give it a Remote Control name to change that.",
                esc(&dir)
            )
        };
        b.push_str(&format!(
            "<section class=\"card\" id=\"claude-app\"><h2>Claude app</h2><p>{text}</p><p class=\"hint\">{shown}</p>\
             <div class=\"buttons\"><form method=\"post\" action=\"/space/{n}/remote\" class=\"inline\" data-confirm=\"{}? The space restarts.\">{}\
             <input type=\"hidden\" name=\"on\" value=\"{on}\"><button class=\"{class}\">{label}</button></form>{}</div></section>",
            esc(label),
            csrf(c),
            rename_dialog(c, &format!("/space/{n}/rc-name"), "in the Claude app", "rc_name", &s.rc_name, "", "")
        ));
    }
    if s.has(crate::config::CODEX) {
        b.push_str(&codex_remote_card(c, s));
    }
    b.push_str(&agents_card(c, s, &o.agents));
    b.push_str(&sharing_card(c, s, lvl));
    b.push_str(&format!(
        "<section class=\"card danger\"><h2>Delete</h2><p>Stops the space and removes its user. Its files and \
         conversations are archived on the hub unless you purge them.</p><form method=\"post\" action=\"/space/{n}/rm\" \
         class=\"stack\" data-confirm=\"Delete space {}?\">{}<label class=\"check\"><input type=\"checkbox\" name=\"purge\"> \
         Also delete its files</label>{}{}<button class=\"danger\">Delete space</button></form></section></section>",
        esc(&s.name),
        csrf(c),
        {
            let folders: Vec<String> = s
                .machines
                .iter()
                .filter_map(|m| {
                    m.srv
                        .as_ref()
                        .map(|d| format!("<code>/srv/{}</code> on {}", esc(d), esc(&m.host)))
                })
                .collect();
            if folders.is_empty() {
                String::new()
            } else {
                format!(
                    "<label class=\"check\"><input type=\"checkbox\" name=\"purge_data\"> Also delete its folders, \
                     {} (kept otherwise)</label>",
                    folders.join(", ")
                )
            }
        },
        code_field()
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
        .map(|(a, l)| format!("<li><b>{}</b> may {l}</li>", esc(a)))
        .collect();
    let options = |v: &[&String]| -> String {
        v.iter()
            .map(|a| format!("<option>{}</option>", esc(a)))
            .collect()
    };
    let mut out = format!(
        "<section class=\"card\" id=\"sharing\"><h2>Sharing</h2><p>Owner: <b>{}</b>.</p>\
         <p class=\"hint\"><b>View</b>: read its chats, terminal and state. <b>Use</b>: also type into its chats, \
         answer Claude, start and stop chats and the space. <b>Manage</b>: also change its settings and its \
         logins on its machines, share it, delete it. Hub admins may do everything. Every message sent from the hub is recorded \
         with the account that sent it.</p><ul>{}</ul>",
        esc(s.owner.as_deref().unwrap_or("the hub admins")),
        if list.is_empty() {
            "<li>Not shared.</li>".to_string()
        } else {
            list
        }
    );
    if !others.is_empty() {
        out.push_str(&format!(
            "<form method=\"post\" action=\"/space/{n}/share\" class=\"grid\">{}\
             <label>Account <select name=\"account\">{}</select></label>\
             <label>May <select name=\"level\"><option value=\"view\">view</option><option value=\"use\">use</option>\
             <option value=\"manage\">manage</option><option value=\"none\">nothing (stop sharing)</option></select></label>\
             {}<button>Share</button></form>",
            csrf(c),
            options(&others),
            code_field()
        ));
    }
    if lvl == Level::Owner {
        out.push_str(&format!(
            "<details class=\"sub\"><summary>Give it to another account</summary>\
             <form method=\"post\" action=\"/space/{n}/owner\" class=\"grid\" data-confirm=\"Give {} away? You may still manage it.\">{}\
             <label>To <select name=\"account\">{}<option value=\"\">the hub admins only</option></select></label>\
             {}<button>Give</button></form></details>",
            esc(&s.name),
            csrf(c),
            options(&others),
            code_field()
        ));
    }
    out.push_str("</section>");
    out
}

/// Bringing a chat in from a file.
fn import_card(c: &Ctx, s: &SpaceView) -> String {
    let n = url_encode(&s.name);
    format!(
        "<section class=\"card\" id=\"import\"><h2>Import a chat</h2><p class=\"hint\">From a file: a Claude Code \
         transcript (<code>~/.claude/projects/…/ID.jsonl</code> on your computer), a Codex session \
         (<code>~/.codex/sessions/…/rollout-….jsonl</code>), or a chat exported from a hub (JSON, or the OpenAI \
         messages). A Claude transcript comes into Claude whole and goes on as it was; anything else starts a new \
         chat here that reads it. Up to 12 MB here; larger with <code>sudo thorn chat import</code>.</p>\
         <form method=\"post\" action=\"/space/{n}/chat-import\" class=\"stack\" data-import>{}\
         <input type=\"file\" name=\"file\" accept=\".jsonl,.json,application/json\" required>\
         <div class=\"buttons\"><button class=\"primary\">Import</button><span class=\"hint import-status\" \
         aria-live=\"polite\"></span></div></form></section>",
        csrf(c)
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
                "<section class=\"card\"><h2>Chats</h2><p class=\"t-bad\">{}</p></section>",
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
             {hidden}<button class=\"link danger-text\">Delete</button></form>",
            if ch.window {
                format!("Stop and delete the chat {}?", esc(&ch.title))
            } else {
                format!("Delete the chat {}?", esc(&ch.title))
            },
            csrf(c)
        )
        };
        let side = if !can_use {
            if running {
                "<span class=\"badge\">running now</span>".to_string()
            } else {
                String::new()
            }
        } else if ch.window {
            // Started from the hub: stopped from here too.
            format!(
                "<span class=\"badge\">running now</span><form method=\"post\" action=\"/space/{n}/chat-stop\" \
                 class=\"inline\" data-confirm=\"Stop this chat? It leaves the Claude app; Continue brings it back.\">\
                 {}{hidden}<button class=\"link\">Stop</button></form>{delete}",
                csrf(c)
            )
        } else if running {
            let how = if ch.main {
                "the space runs this chat: start or continue another one to switch"
            } else {
                "running in the Claude app: end it there to delete it here"
            };
            format!("<span class=\"badge\" title=\"{how}\">running now</span>")
        } else {
            let confirm = if one {
                "Continue this chat? The space restarts into it."
            } else {
                "Continue this chat? It runs next to the others and shows in the Claude app."
            };
            format!(
                "<form method=\"post\" action=\"/space/{n}/chat-open\" class=\"inline\" \
                 data-confirm=\"{confirm}\">{}{hidden}<button class=\"link\">Continue</button></form>{delete}",
                csrf(c)
            )
        };
        rows.push_str(&format!(
            "<li class=\"chat\"><div class=\"chat-main\"><a class=\"chat-title\" href=\"/space/{n}/chat/{id}\">{}</a>\
             <span class=\"item-meta\">{} · {} KB · <code>{}</code></span></div>\
             <div class=\"chat-actions\">{side}</div></li>",
            esc(&ch.title),
            ago(now.saturating_sub(ch.modified)),
            ch.kb,
            esc(&ch.id[..8.min(ch.id.len())]),
        ));
    }
    let (confirm, how) = if one {
        (
            "The space restarts into it; the current chat stays in the list.".to_string(),
            "This space runs one chat at a time: start a new one, or continue an earlier one, and the space restarts into it."
                .to_string(),
        )
    } else {
        (
            "It runs next to the others and shows in the Claude app.".to_string(),
            format!(
                "Chats started here run next to the ones from the Claude app, and show there too (under <b>{}</b>). \
                 They run until closed or the space stops.",
                esc(&s.rc_name)
            ),
        )
    };
    let new_chat = if !can_use {
        String::new()
    } else {
        pop_dialog(
        c,
        &format!("/space/{n}/chat-new"),
        "+ New chat",
        "primary",
        "New chat",
        &format!(
            "<p class=\"hint\">{}</p>{}\
             <p class=\"hint\">The Claude app shows it by the start of its id and this name \
             (<code>9cf982e0 name</code>). To rename it later, type <code>/rename NAME</code> in the chat.</p>",
            esc(&confirm),
            new_chat_fields(crate::config::CLAUDE, c.chat),
        ),
        "Start chat",
    )
    };
    format!(
        "<section class=\"card\" id=\"chats\"><div class=\"page-head\"><h2>{}</h2>{new_chat}</div>\
         <p class=\"hint\">{how} Newest first, under Claude's name for each (rename one by typing \
         <code>/rename NAME</code> in it). Deleting removes the hub's copy; the Claude app may still list it.</p>{}</section>",
        if s.agents.len() > 1 { "Claude chats" } else { "Chats" },
        if rows.is_empty() {
            "<p>No chats yet.</p>".to_string()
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

/// The items of a chat, as HTML.
fn chat_items_html(items: &[crate::chat::Item]) -> String {
    let mut out = String::new();
    for it in items {
        match it.kind.as_str() {
            "user" => out.push_str(&format!(
                "<div class=\"msg user\">{}<div class=\"bubble\">{}</div></div>",
                it.by
                    .as_ref()
                    .map(|b| format!("<span class=\"by\">{}</span>", esc(b)))
                    .unwrap_or_default(),
                esc(&it.text)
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
                        "error".to_string()
                    } else if lines == 0 {
                        "done".to_string()
                    } else {
                        format!("{lines} line{}", if lines == 1 { "" } else { "s" })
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
        "Default model".into()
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
            "<div class=\"chat-state busy\"><span class=\"dot\"></span>Claude is working{}</div>",
            if may && feed.typing {
                key("Escape", "Stop", "")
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
                "<div class=\"chat-state asking\"><b>Claude is asking</b><pre class=\"code\">{}</pre>\
                 <div class=\"choices\">{buttons}</div>{}</div>",
                esc(&sc.question),
                if may {
                    "<p class=\"hint\">Read it, then pick. Messages wait until it is answered.</p>"
                } else {
                    ""
                }
            )
        }
        "stopped" if !may_use(feed) => "<div class=\"chat-state\">This chat is not running.</div>".to_string(),
        "stopped" => format!(
            "<div class=\"chat-state\">This chat is not running. <form method=\"post\" action=\"/space/{n}/chat-open\" \
             class=\"inline\">{}<input type=\"hidden\" name=\"id\" value=\"{id}\"><button>Continue it</button></form></div>",
            csrf(c)
        ),
        "elsewhere" => "<div class=\"chat-state\">This chat runs in the Claude app: read along here, type there \
                        (or end it there and continue it here)."
            .to_string(),
        _ => String::new(),
    };
    format!("{asks}{state}")
}

/// One root command asked for: what, where, why to look twice, and (while
/// it waits, for an unlocked browser) approve and refuse.
fn ask_card(c: &Ctx, a: &crate::asks::Ask, back_to: &str) -> String {
    let input = if a.input_len > 0 {
        format!(
            "<details open><summary>Its standard input ({} bytes{})</summary><pre class=\"code\">{}</pre></details>",
            a.input_len,
            if (a.input.len() as u64) < a.input_len {
                ", the first 1 MB"
            } else {
                ""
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
        ("waiting", _) => "waiting".to_string(),
        ("done", Some(rc)) => format!("ran, exit {rc}; approved by {}", esc(&a.by)),
        ("done", None) => format!("ran; approved by {}", esc(&a.by)),
        ("approved", _) => format!("approved by {}", esc(&a.by)),
        ("denied", _) => format!(
            "refused by {}{}",
            esc(&a.by),
            if a.reason.is_empty() {
                String::new()
            } else {
                format!(": {}", esc(&a.reason))
            }
        ),
        (s, _) => esc(s),
    };
    let actions = if !a.waiting() {
        String::new()
    } else if !c.chat {
        "<p class=\"hint\">To approve or refuse, unlock this browser first (as for typing into chats: \
         open a chat and unlock it).</p>"
            .to_string()
    } else {
        format!(
            "<div class=\"buttons\"><form method=\"post\" action=\"/approvals/{id}/approve\" class=\"inline\" \
             data-confirm=\"Run this as root on {host}?\">{csrf}<input type=\"hidden\" name=\"back\" value=\"{back}\">\
             <button class=\"danger\">Approve: run as root</button></form>\
             <form method=\"post\" action=\"/approvals/{id}/deny\" class=\"inline\">{csrf}\
             <input type=\"hidden\" name=\"back\" value=\"{back}\"><input name=\"reason\" placeholder=\"why not (optional)\">\
             <button>Refuse</button></form></div>",
            id = esc(&a.id),
            host = esc(&a.host),
            csrf = csrf(c),
            back = esc(back_to)
        )
    };
    format!(
        "<article class=\"item ask\"><div class=\"item-head\"><a class=\"item-name\" href=\"/space/{}\">{}</a>\
         <span class=\"badge admin\">root on {}</span><span class=\"badge\">{status}</span></div>\
         <p class=\"item-meta\">asked {} · in <code>{}</code> · {}</p><pre class=\"code\">{}</pre>{input}{flags}{actions}</article>",
        url_encode(&a.space),
        esc(&a.space),
        esc(&a.host),
        when_utc(a.time),
        esc(&a.cwd),
        esc(&a.id),
        esc(&a.cmd)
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
                    "Approvals",
                    &format!("<pre class=\"flash err\">{}</pre>", esc(&e)),
                    flash,
                ),
            )
        }
    };
    let (waiting, done): (Vec<_>, Vec<_>) = asks.iter().partition(|a| a.waiting());
    let mut b = String::from(
        "<h1>Approvals</h1><p class=\"hint\">Spaces with root on approval ask here for each command they want \
         run as root. What you approve runs exactly as shown, with the input shown. Unanswered asks lapse after \
         10 minutes.</p>",
    );
    if waiting.is_empty() {
        b.push_str("<p>Nothing is waiting.</p>");
    }
    for a in &waiting {
        b.push_str(&ask_card(c, a, "/approvals"));
    }
    if !done.is_empty() {
        b.push_str("<h2>Earlier</h2>");
        for a in done.iter().take(50) {
            b.push_str(&ask_card(c, a, "/approvals"));
        }
    }
    Reply::Html(200, page(c, "Approvals", &b, flash))
}

/// The account may type into the space's chats.
fn may_use(feed: &crate::chat::Feed) -> bool {
    feed.level.map_or(true, |l| l >= crate::state::Level::Use)
}

fn chat_page(c: &Ctx, name: &str, id: &str, flash: &Flash) -> Reply {
    if !chat_id_ok(id) {
        return Reply::Html(404, page(c, "Not found", "<h1>Not found</h1>", flash));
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
            return Reply::Html(404, page(c, "Chat", &body, flash));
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
                "xhigh" => "Extra high",
                "max" => "Max",
                "low" => "Low",
                "medium" => "Medium",
                "high" => "High",
                _ => "Auto",
            };
            format!("<button type=\"button\" data-send=\"/effort {e}\" data-effort=\"{e}\">{label}</button>")
        })
        .collect();
    let composer = if !may_use(&feed) {
        "<p class=\"hint\">You may read this chat; typing into it needs <b>use</b> of the space.</p>".to_string()
    } else if !feed.typing {
        String::new()
    } else if !c.chat {
        format!(
            "<form method=\"post\" action=\"/space/{n}/chat/{id}/unlock\" class=\"card stack chat-unlock\">{}\
             <h2>Type into chats from this browser</h2><p class=\"hint\">A message here is a message from you, to a \
             Claude that can change your machines. Confirm it is you, once for this browser: it stays unlocked as long as \
             a login lasts (<code>web.session_hours</code>), and the Account page lists it.</p>\
             <label>Password <input name=\"password\" type=\"password\" autocomplete=\"current-password\" required></label>\
             {}<div><button class=\"primary\">Unlock</button></div></form>",
            csrf(c),
            code_field()
        )
    } else {
        format!(
            "<form method=\"post\" action=\"/space/{n}/chat/{id}/send\" id=\"composer\" class=\"composer\">{}\
             <div id=\"attached\" class=\"attached\"></div>\
             <div class=\"composer-row\">\
             <div class=\"plus-wrap\"><button type=\"button\" class=\"plus\" id=\"plus\" aria-label=\"Add\" hidden>+</button>\
             <div class=\"plus-menu\" id=\"plus-menu\" hidden>\
             <button type=\"button\" data-act=\"file\">Add files or photos</button>\
             <button type=\"button\" data-act=\"slash\">Slash commands</button></div></div>\
             <textarea name=\"text\" id=\"chat-text\" rows=\"1\" placeholder=\"Message Claude; / for commands\" required></textarea>\
             <button class=\"primary send\">Send</button></div>\
             <div class=\"composer-foot\"><div class=\"model-wrap\">\
             <button type=\"button\" class=\"link model-btn\" id=\"model-btn\" data-model=\"{}\" data-effort=\"{}\" hidden>{}</button>\
             <div class=\"plus-menu model-menu\" id=\"model-menu\" hidden><p class=\"menu-h\">Model</p>{models}\
             <p class=\"menu-h\">Effort</p>{efforts}</div></div></div>\
             <input type=\"file\" id=\"chat-file\" multiple hidden>\
             <ul class=\"slash\" id=\"slash\" hidden>{slash}</ul></form>",
            csrf(c),
            esc(if feed.model.is_empty() { &feed.model_setting } else { &feed.model }),
            esc(&feed.effort),
            esc(&model_button(&feed.model, &feed.model_setting, &feed.effort)),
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
        esc(if feed.title.is_empty() { "Chat" } else { feed.title.as_str() }),
        (if feed.level >= Some(crate::state::Level::Manage) {
            move_pop(c, name, &format!("/space/{n}/chat/{id}"), true)
        } else {
            String::new()
        }) + &export_pop(&format!("/space/{n}/chat/{id}")),
        esc(&id[..8.min(id.len())]),
        if feed.cut {
            format!(
                "<p class=\"older\"><button type=\"button\" class=\"link\" id=\"chat-older\" data-start=\"{}\">\
                 Load earlier messages</button></p>",
                feed.start
            )
        } else {
            String::new()
        },
        chat_items_html(&feed.items),
        chat_state_html(c, &n, id, &feed),
    );
    Reply::Html(
        200,
        page(
            c,
            if feed.title.is_empty() {
                "Chat"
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
    bridged: bool,
    form: &HashMap<String, String>,
    here: &str,
) -> Reply {
    match get::<crate::migrate::Moved>(
        c,
        Op::ChatMove {
            name: name.into(),
            id: id.into(),
            bridged,
            to: f(form, "to").into(),
        },
    ) {
        Ok(m) => back(
            &m.page(),
            Ok(if !m.note.is_empty() {
                m.note.clone()
            } else if m.carried {
                format!("carried over from {name}: this chat reads the old one, which stays there")
            } else {
                format!("moved here from {name}")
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
        .filter(|s| s.has(crate::config::CLAUDE) || s.bridged.is_some())
        .map(|s| {
            let how = if claude_chat && s.has(crate::config::CLAUDE) {
                "moves whole"
            } else {
                "carried over"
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
        "Move",
        "",
        "Move to another space",
        &format!(
            "<label>Space <select name=\"to\">{options}</select></label><p class=\"hint\">A Claude chat moves \
             whole to a space with Claude: it leaves this one, and goes on there as it was. Otherwise it is \
             carried over: a new chat there gets all of this one as a file and goes on from it; this chat \
             stays here.</p>"
        ),
        "Move",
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
                esc(f.1)
            )
        })
        .collect();
    format!(
        "<details class=\"pop\"><summary class=\"btn\">Export</summary>\
         <form method=\"get\" action=\"{}/export\" class=\"stack pop-body\" role=\"dialog\" aria-label=\"Export\">\
         <h2>Export this chat</h2><p class=\"hint\">The whole chat as one file. Secrets the hub knows are masked.</p>\
         {options}<div class=\"buttons\"><button class=\"primary\">Download</button>\
         <button type=\"button\" class=\"link\" data-close hidden>Cancel</button></div></form></details>",
        esc(here)
    )
}

fn chat_export(
    c: &Ctx,
    name: &str,
    id: &str,
    bridged: bool,
    query: &HashMap<String, String>,
) -> Reply {
    let ok = if bridged {
        crate::codex::id_ok(id)
    } else {
        chat_id_ok(id)
    };
    let format = query.get("format").map_or("md", |f| f.as_str());
    let Ok((_, _, kind, _)) = crate::export::format(format) else {
        return Reply::Text("no such format".into());
    };
    if !ok {
        return Reply::Text("no such chat".into());
    }
    let t = match get::<crate::export::Transcript>(
        c,
        Op::ChatExport {
            name: name.into(),
            id: id.into(),
            bridged,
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
                "html": chat_items_html(&feed.items),
                "start": feed.start,
                "cut": feed.cut,
            })
            .to_string(),
        ),
        Ok(feed) => Reply::Json(
            200,
            serde_json::json!({
                "html": chat_items_html(&feed.items),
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
                    format!("{here}?ok=unlocked"),
                    Some(format!(
                        "{CHAT_COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={age}"
                    )),
                )
            }
            Err(e) => back(&here, Err(e)),
        },
        "move" => chat_moved(c, name, id, false, form, &here),
        "send" => answer(
            get(
                c,
                Op::ChatSend {
                    name: name.into(),
                    id: id.into(),
                    text: f(form, "text").into(),
                },
            ),
            "sent",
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
            "pressed",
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
            "saved",
        ),
        _ => Reply::Json(404, "{\"error\":\"no such action\"}".into()),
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
                    " <span class=\"badge bad\" title=\"{}\">seen in a chat: replace it</span>",
                    esc(&format!("{} ({})", l.place, when_utc(l.at)))
                ));
            }
            if v.due {
                badges.push_str(" <span class=\"badge warn\">time to replace it</span>");
            }
            if !v.waiting.is_empty() {
                badges.push_str(&format!(
                    " <span class=\"badge\">not yet on {}</span>",
                    esc(&v.waiting.join(", "))
                ));
            }
            let url = if v.meta.url.is_empty() {
                String::new()
            } else {
                format!(
                    " · <a href=\"{}\" rel=\"noreferrer noopener\" target=\"_blank\">make a new one</a>",
                    esc(&v.meta.url)
                )
            };
            let rm = if can_manage {
                format!(
                    "<details class=\"pop\"><summary class=\"btn\">Remove</summary><div class=\"pop-body\">\
                     <form method=\"post\" action=\"/space/{n}/secret-rm\" class=\"stack\">{}\
                     <input type=\"hidden\" name=\"secret\" value=\"{}\"><h2>Remove {}</h2>\
                     <p>From the hub and from {}.</p>{}<div class=\"buttons\"><button class=\"danger\">Remove</button></div>\
                     </form></div></details>",
                    csrf(c),
                    esc(&v.meta.name),
                    esc(&v.meta.name),
                    esc(&v.meta.hosts.join(", ")),
                    code_field()
                )
            } else {
                String::new()
            };
            format!(
                "<li class=\"chat\"><div class=\"chat-main\"><span class=\"chat-title\"><code>{}</code>{badges}</span>\
                 <span class=\"item-meta\">{} on {} · version {}, set {}{url}{}</span></div>\
                 <div class=\"chat-actions\">{rm}</div></li>",
                esc(&v.meta.name),
                esc(&v.path),
                esc(&v.meta.hosts.join(", ")),
                v.meta.version,
                when_utc(v.meta.set_at),
                if v.meta.note.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", esc(&v.meta.note))
                },
            )
        })
        .collect();
    let rows = if rows.is_empty() {
        "<p>No secrets yet.</p>".to_string()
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
            "<details class=\"card add\"><summary>+ Set a secret</summary>\
             <form method=\"post\" action=\"/space/{n}/secret-set\" class=\"stack\" autocomplete=\"off\">{}\
             <p class=\"hint\">A new name adds one; an existing name replaces its value. The value is not shown again, \
             on any page.</p>\
             <div class=\"fields\"><label>Name <input name=\"secret\" required pattern=\"[a-z0-9][a-z0-9_\\-]{{0,39}}\" \
             placeholder=\"resend\"></label>\
             <label>Restart when it changes <input name=\"restart\" placeholder=\"shop.service (optional)\"></label></div>\
             <label>Value <textarea name=\"value\" rows=\"2\" required spellcheck=\"false\" class=\"secret-value\"></textarea></label>\
             <div>Machines {hosts}</div>\
             <div class=\"fields\"><label>Where to make a new one <input name=\"url\" type=\"url\" placeholder=\"https://… (optional)\"></label>\
             <label>Remind to replace it after (days) <input name=\"remind\" type=\"number\" min=\"0\" max=\"3650\" value=\"90\"></label></div>\
             <label>Note <input name=\"note\" maxlength=\"500\" placeholder=\"what it may do, e.g. sending only, for shop.example.com\"></label>\
             {}<div><button class=\"primary\">Set</button></div></form></details>",
            csrf(c),
            code_field()
        )
    } else {
        String::new()
    };
    format!(
        "<section class=\"card\" id=\"secrets\"><h2>Secrets</h2><p class=\"hint\">Keys and passwords this space's programs \
         use. Each goes to its machines as a file only this space's logins read (<code>{}/&lt;space&gt;/&lt;name&gt;</code>); \
         the space's instructions name it and say how to use it, never its value. If a value shows up in a chat, it is \
         masked here, marked, and you are notified: replace it. Give each the least it needs (a sending-only key, one \
         domain).</p>{rows}{form}</section>",
        crate::secrets::REMOTE_DIR
    )
}

/// The space's machines: how it logs in to each, root there, changing
/// either, taking a machine from it; and (hub admins) adding one.
fn machines_card(c: &Ctx, s: &SpaceView, o: &Overview, can_manage: bool) -> String {
    use crate::state::Tier;
    let n = url_encode(&s.name);
    let several = s.machines.len() > 1;
    let mut out = format!(
        "<section class=\"card\" id=\"machines\"><h2>Machines</h2><p class=\"hint\">This space works on {}. Each \
         machine has its own login for it; one space at a time may have root on a machine.</p>",
        if several {
            format!("{} machines", s.machines.len())
        } else {
            "one machine".to_string()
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
            "<b>no login yet</b>".to_string()
        } else {
            format!("<b>{}</b>", esc(&m.login))
        };
        let what = match m.tier {
            Tier::ReadOnly => "reads logs and container status, and changes nothing",
            Tier::User => "an ordinary user: its own files and containers, no sudo",
            Tier::Root => "can change anything there",
        };
        let mut text = format!("<p>Logs in as {login} ({}): {what}.</p>", m.tier);
        match &m.root {
            Some(r) => {
                let until = match r.until {
                    Some(u) => format!(
                        "until {} ({} left), then it logs in as {}",
                        when_utc(u),
                        esc(&crate::ops::describe_left(u, crate::state::now())),
                        m.access
                    ),
                    None if r.ask => "on approval: each command it wants as root waits for you \
                                      (<a href=\"/approvals\">Approvals</a>), until taken back"
                        .into(),
                    None => "until taken back".into(),
                };
                text.push_str(&format!("<p class=\"t-bad\">Root {until}.</p>"));
            }
            None => text.push_str(&format!(
                "<p class=\"hint\">Its usual login there: <b>{}</b>.</p>",
                m.access
            )),
        }
        // Who else has root there.
        let holder = o
            .spaces
            .iter()
            .find(|x| x.name != s.name && x.machine(&m.host).is_some_and(|y| y.root.is_some()));
        if let Some(x) = holder {
            text.push_str(&format!(
                "<p class=\"hint\">{} has root on {} now; one space at a time may.</p>",
                esc(&x.name),
                esc(&m.host)
            ));
        }
        if let Some(d) = &m.srv {
            text.push_str(&format!(
                "<p class=\"hint\">Its folder there: <code>/srv/{}</code>.</p>",
                esc(d)
            ));
        }
        let mut actions = String::new();
        if m.root.is_some() {
            actions.push_str(&format!(
                "<form method=\"post\" action=\"/space/{n}/root-off\" class=\"inline\" data-confirm=\"Take root on {} \
                 back now? What it runs as root there is cut off.\">{}{hidden}<button class=\"danger\">Take root back</button></form>",
                esc(&m.host),
                csrf(c)
            ));
        }
        if can_manage {
            let usual: Vec<Tier> = tiers.iter().copied().filter(|t| *t != Tier::Root).collect();
            if usual.len() > 1 {
                let opts: String = usual
                    .iter()
                    .map(|t| {
                        format!(
                            "<option value=\"{t}\"{}>{t}</option>",
                            if m.access.tier() == *t {
                                " selected"
                            } else {
                                ""
                            }
                        )
                    })
                    .collect();
                actions.push_str(&pop_dialog(
                    c,
                    &format!("/space/{n}/access"),
                    "Usual login…",
                    "",
                    &format!("Usual login on {}", m.host),
                    &format!(
                        "{hidden}<p class=\"hint\">Applies at once: its open connections close; the space and its \
                         chats go on. Going up to user takes a code; going down does not.</p>\
                         <label>Login <select name=\"access\">{opts}</select></label>{}",
                        code_field()
                    ),
                    "Change",
                ));
            }
            if tiers.contains(&Tier::Root) {
                let take = match holder {
                    Some(x) => format!(
                        "<label class=\"check\"><input type=\"checkbox\" name=\"take\" value=\"1\" required> Take root \
                         from {} (it goes back to its usual login there)</label>",
                        esc(&x.name)
                    ),
                    None => String::new(),
                };
                actions.push_str(&pop_dialog(
                    c,
                    &format!("/space/{n}/root"),
                    if m.root.is_some() { "Change root time…" } else { "Root for…" },
                    if m.root.is_some() || holder.is_some() { "" } else { "primary" },
                    &format!("Root on {}", m.host),
                    &format!(
                        "{hidden}<p class=\"hint\">It can change anything on {} until then, through <code>sudo</code> \
                         on its own login. When the time is up it goes back to its usual login ({}); its chats go \
                         on.</p>{}{take}{}",
                        esc(&m.host),
                        m.access,
                        root_select("8h", h.is_some_and(|h| h.ask)),
                        code_field()
                    ),
                    "Give root",
                ));
            }
            if several {
                actions.push_str(&format!(
                    "<form method=\"post\" action=\"/space/{n}/disconnect\" class=\"inline\" data-confirm=\"Take {} from \
                     {}? Its root and logins there go; its folder there stays.\">{}{hidden}<button class=\"link\">Remove \
                     from this space</button></form>",
                    esc(&m.host),
                    esc(&s.name),
                    csrf(c)
                ));
            }
        }
        let note = match h {
            Some(h) if h.setup.is_none() && h.user == "root" => format!(
                "<p class=\"hint\">{} is not set up for logins of each space's own yet, so its spaces have root or \
                 nothing. Set it up on <a href=\"/host/{}\">its page</a>.</p>",
                esc(&h.name),
                url_encode(&h.name)
            ),
            Some(h) if h.setup.is_none() => format!(
                "<p class=\"hint\">blackthorn reaches {} as {}, so its spaces log in as that user and get no root. \
                 See <a href=\"/host/{}\">its page</a> for more.</p>",
                esc(&h.name),
                esc(&h.user),
                url_encode(&h.name)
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
        for t in ["user", "read-only"] {
            let on = offers(first, t);
            access.push_str(&format!(
                "<option value=\"{t}\"{}{}>{t}</option>",
                if on && !picked { " selected" } else { "" },
                if on { "" } else { " disabled hidden" }
            ));
            picked |= on;
        }
        // Reached only as root, not set up: its spaces log in as root.
        if !picked {
            access = "<option value=\"user\" selected>root (all it has)</option>".into();
        }
        let limits = first.limits.clone().unwrap_or_default();
        out.push_str(&format!(
            "<form method=\"post\" action=\"/space/{n}/connect\" class=\"grid add-machine\" data-offers>{}\
             <label>Add a machine <select name=\"host\">{hosts}</select></label>\
             <label>Login <select name=\"access\">{access}</select></label>{}<button>Add</button></form>\
             <p class=\"hint\" data-limits{}>{}</p>\
             <p class=\"hint\">Its chats can then work on that machine too. Root there is given separately, for a \
             time.</p>",
            csrf(c),
            code_field(),
            if limits.is_empty() { " hidden" } else { "" },
            esc(&limits),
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
                "<section class=\"card\" id=\"activity\"><h2>Activity</h2><p class=\"t-bad\">{}</p></section>",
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
                    "<li class=\"act by\"><span class=\"item-meta\">{} · chat <code>{}</code> · <b>{}</b> {}</span>{}</li>",
                    ago(now.saturating_sub(e.t)),
                    esc(&e.chat),
                    esc(&e.by),
                    if e.msg.is_empty() { "" } else { "sent" },
                    if e.msg.is_empty() {
                        format!("<span>{}</span>", esc(&e.note))
                    } else {
                        format!("<pre class=\"cmd\">{}</pre>", esc(&e.msg))
                    }
                );
            }
            if !e.note.is_empty() {
                return format!(
                    "<li class=\"act note\"><span class=\"item-meta\">{} · chat {}</span><span class=\"t-bad\">{}</span></li>",
                    ago(now.saturating_sub(e.t)),
                    esc(&e.chat),
                    esc(&e.note)
                );
            }
            format!(
                "<li class=\"act\"><span class=\"item-meta\">{} · chat <code>{}</code>{}</span><pre class=\"cmd\">{}</pre></li>",
                ago(now.saturating_sub(e.t)),
                esc(&e.chat),
                e.host()
                    .map(|h| format!(" · on <b>{}</b>", esc(h)))
                    .unwrap_or_default(),
                esc(&e.cmd)
            )
        })
        .collect();
    format!(
        "<section class=\"card\" id=\"activity\"><h2>Activity</h2><p class=\"hint\">The commands its chats ran, \
         newest first, copied every minute into a log on the hub that the space cannot change (all of it: \
         <code>sudo thorn log {}</code>). Machines with logins of each space's own also keep their own record, \
         which only root there reads: <code>/var/log/blackthorn/commands.log</code>.</p>{}</section>",
        esc(&s.name),
        if rows.is_empty() {
            "<p>Nothing yet.</p>".to_string()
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
        o.push_str("<option value=\"forever\">until removed</option>");
    }
    format!("<label>For <select name=\"duration\">{o}</select></label>")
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
            .map(|r| format!("secret {} set: {}", f(form, "secret").trim(), r.join("; "))),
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
            .map(|r| format!("secret {} removed: {}", f(form, "secret"), r.join("; "))),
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
                    serde_json::json!({ "ok": "imported", "data": m.page() }).to_string(),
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
            back(&here, r.map(|_| "sent".into()))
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
                    "Sign in",
                    &format!(
                        "<section class=\"card narrow\"><h1>Sign in {}</h1><ol class=\"steps\">\
                         <li><a class=\"btn primary\" href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">Open the sign-in page</a></li>\
                         <li>Sign in, then enter this code there: <code class=\"big-code\">{}</code></li>\
                         <li><form method=\"post\" action=\"/space/{}/login-finish\" class=\"stack\">{}{agent_field}\
                         <button class=\"primary\">I entered it</button></form></li></ol>\
                         <p class=\"hint\">The code works for a few minutes. Codex finishes by itself once it is entered.</p>{}</section>",
                        esc(name),
                        esc(&url),
                        esc(&code),
                        url_encode(name),
                        csrf(c),
                        button(c, &format!("/space/{}/login-cancel", url_encode(name)), "Cancel", "link", &agent_field)
                    ),
                    &Flash::default(),
                ),
            ),
            Ok(ops::LoginStarted { url, code: None }) => Reply::Html(
                200,
                page(
                    c,
                    "Sign in",
                    &format!(
                        "<section class=\"card narrow\"><h1>Sign in {}</h1><ol class=\"steps\">\
                         <li><a class=\"btn primary\" href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">Open the sign-in page</a></li>\
                         <li>Sign in, then copy the code it shows.</li><li><form method=\"post\" \
                         action=\"/space/{}/login-finish\" class=\"stack\">{}{agent_field}<label>Code <input name=\"code\" required \
                         autocomplete=\"off\"></label><button class=\"primary\">Finish</button></form></li></ol>{}</section>",
                        esc(name),
                        esc(&url),
                        url_encode(name),
                        csrf(c),
                        button(c, &format!("/space/{}/login-cancel", url_encode(name)), "Cancel", "link", &agent_field)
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
            back(&here, r.map(|_| "signed in; it is starting".into()))
        }
        "login-key" => {
            let r = get::<serde_json::Value>(
                c,
                Op::LoginApiKey {
                    name: name.into(),
                    key: f(form, "key").into(),
                },
            );
            back(&here, r.map(|_| "signed in; it is starting".into()))
        }
        "login-cancel" => {
            let r = get::<serde_json::Value>(
                c,
                Op::LoginCancel {
                    name: name.into(),
                    agent: agent.clone(),
                },
            );
            back(&here, r.map(|_| "sign-in cancelled".into()))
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
                        "renamed and restarted with the new Remote Control name; the old one \
                         stays in the Claude app, offline"
                            .into()
                    } else {
                        "renamed".into()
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
                Ok(Some(p)) => back("/spaces", Ok(format!("deleted {name}; files archived in {p}"))),
                Ok(None) => back("/spaces", Ok(format!("deleted {name}"))),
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
                    Some(p) => format!("{a} removed; its files are archived in {p}"),
                    None => format!("{a} removed with its files"),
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
                    format!(
                        "Remote Control {}{}",
                        if on { "on" } else { "off" },
                        if restarted { "; the space restarted" } else { "" }
                    )
                }),
            )
        }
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
                    format!(
                        "Remote Control {}{}",
                        if on { "on" } else { "off" },
                        if restarted { "; Codex restarted" } else { "" }
                    )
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
                format!(
                    "Pairing code {}: enter it in the Codex app, Settings › Connections, add a device{}",
                    p.code,
                    if left > 0 {
                        format!(", within {} minutes", (left + 59) / 60)
                    } else {
                        String::new()
                    }
                )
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
            .map(|_| "device removed: it can no longer reach this space".to_string()),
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
                    "Remote Control name changed; the space restarted under it. The old \
                     name stays in the Claude app, offline"
                        .into()
                } else {
                    "Remote Control name changed".into()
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
                                Ok(_) => Ok("new chat started with your message".into()),
                                Err(e) => Err(format!(
                                    "the chat started, but the message was not sent ({e}): send it here"
                                )),
                            },
                        );
                    }
                    let what = if action == "chat-new" { "new chat started" } else { "back in that chat" };
                    let more = if o.window {
                        "; it shows in the Claude app too"
                    } else if o.restarted {
                        "; the space restarted into it"
                    } else {
                        "; it runs when the space starts"
                    };
                    back(
                        &format!("{here}/chat/{}", url_encode(&o.id)),
                        Ok(format!("{what}{more}")),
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
            .map(|_| "chat deleted".into()),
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
            .map(|_| "chat stopped".into()),
        ),
        _ => back(&here, Err("unknown action".into())),
    }
}

fn hosts_page(c: &Ctx, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, "Machines", flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let mut b = String::from("<h1>Machines</h1>");
    b.push_str(&format!(
        "<details class=\"card add\"{}><summary>+ Add a machine</summary><p class=\"hint\">Linux or macOS with an SSH server, by IP \
         address (its tailnet address works well). Next you check that blackthorn reached the right machine.</p>\
         <form method=\"post\" action=\"/hosts/scan\" class=\"stack\">{}<div class=\"fields\"><label>Name <input name=\"name\" required \
         placeholder=\"fig\"></label><label>Login <input name=\"target\" required placeholder=\"user@100.80.0.3\"></label>\
         <label class=\"narrow\">Port <input name=\"port\" value=\"22\" inputmode=\"numeric\"></label></div>\
         <div><button class=\"primary\">Next: check it is the right machine</button></div></form></details>",
        if o.hosts.is_empty() { " open" } else { "" },
        csrf(c)
    ));
    if o.hosts.is_empty() {
        b.push_str("<p>No machines yet.</p>");
    } else {
        b.push_str("<div class=\"items\">");
        for h in &o.hosts {
            b.push_str(&host_card(h));
        }
        b.push_str("</div>");
    }
    Reply::Html(200, page(c, "Machines", &b, flash))
}

fn host_card(h: &HostView) -> String {
    format!(
        "<article class=\"item\"><div class=\"item-head\"><span class=\"dot {}\"></span>\
         <a class=\"item-name\" href=\"/host/{}\">{}</a>{}</div>\
         <p class=\"item-meta\">{}@{}{} · {}</p><p class=\"item-meta\">spaces: {}</p><p class=\"{}\">{}</p>{}</article>",
        if h.blocked { "bad" } else { "ok" },
        url_encode(&h.name),
        esc(&h.name),
        match &h.readonly {
            Some(u) => format!("<span class=\"badge ro\">read-only login: {}</span>", esc(u)),
            None => String::new(),
        },
        esc(&h.user),
        h.address,
        if h.port == 22 { String::new() } else { format!(":{}", h.port) },
        h.os,
        if h.spaces.is_empty() { "none".into() } else { esc(&h.spaces.join(", ")) },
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
                "<section class=\"card narrow\"><h1>It is {name}</h1>\
                 <p>blackthorn reached <code>{addr}</code>, and the machine there shows the host keys recorded for \
                 {name} (every SSH server has its own, like an ID card): it is the same machine.</p>\
                 <ul class=\"fingerprints\">{fps}</ul>{}<p><a href=\"{}\">Cancel</a></p></section>",
                form(""),
                esc(cancel),
                name = esc(name),
            );
        }
        // Another machine answers there, or this one was reinstalled.
        Some(false) => {
            return format!(
                "<section class=\"card narrow\"><h1>That is not {name}</h1>\
                 <p class=\"t-bad\">The machine at <code>{addr}</code> shows other host keys than the ones recorded \
                 for {name}: it is another machine (a typo, a wrong address, someone in between), unless {name} \
                 was reinstalled and has new keys.</p><ul class=\"fingerprints\">{fps}</ul>\
                 <p><a href=\"{}\">Stop here</a> unless you know {name} was reinstalled. Then, on {name} itself, \
                 run this and compare its lines with the ones above:</p>{}\
                 <p class=\"hint\">On Windows, in PowerShell as administrator:</p>{}{}</section>",
                esc(cancel),
                copyable("fpcmd", FINGERPRINT_CMD),
                copyable("fpcmdwin", FINGERPRINT_CMD_WIN),
                form(&format!(
                    "<label class=\"check\"><input type=\"checkbox\" name=\"new_keys\" value=\"1\" required> \
                     {} was reinstalled, and these are its new keys</label>",
                    esc(name)
                )),
                name = esc(name),
            );
        }
        None => {}
    }
    format!(
        "<section class=\"card narrow\"><h1>Is this really {name}?</h1>\
         <p>blackthorn reached <code>{addr}</code>. Every SSH server has its own <b>host keys</b>, like an ID card, \
         and these are the fingerprints of the ones it showed:</p><ul class=\"fingerprints\">{fps}</ul>\
         <p>If something else answered at that address (a typo, another machine, someone in between), they would \
         differ. Once you accept them, blackthorn refuses to talk to {name} if they ever change.</p>\
         <ol class=\"steps\"><li>On {name} itself, run this and compare its lines with the ones above \
         (on Linux or macOS):{cmd}<p class=\"hint\">On Windows, in PowerShell as administrator:</p>{wcmd}</li>\
         <li><form method=\"post\" action=\"{action}\" class=\"stack\">{csrf}{hidden}\
         <input type=\"hidden\" name=\"keys\" value=\"{keys}\">{code}<button class=\"primary\">They match: {accept}</button></form></li></ol>\
         <p><a href=\"{cancel}\">They do not match: stop here</a></p></section>",
        name = esc(name),
        addr = esc(&format!("{}:{}", scan.address, scan.port)),
        cmd = copyable("fpcmd", FINGERPRINT_CMD),
        wcmd = copyable("fpcmdwin", FINGERPRINT_CMD_WIN),
        action = esc(action),
        csrf = csrf(c),
        keys = esc(&serde_json::to_string(&scan.host_keys).unwrap_or_default()),
        code = code_field(),
        accept = esc(accept),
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
                &format!("add {name}"),
                "/hosts",
            );
            Reply::Html(200, page(c, "Check the machine", &b, &Flash::default()))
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
        return Reply::Html(404, page(c, name, "<h1>No such machine</h1>", flash));
    };
    let n = url_encode(&h.name);
    let line = get::<String>(c, Op::HostPubkey { name: name.into() }).unwrap_or_else(|e| e);
    let spaces: String = if h.spaces.is_empty() {
        "none. <a href=\"/spaces\">Create one</a>".to_string()
    } else {
        h.spaces
            .iter()
            .map(|s| format!("<a href=\"/space/{}\">{}</a>", url_encode(s), esc(s)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut b = format!(
        "<div class=\"page-head\"><h1><span class=\"dot {}\"></span>{}</h1><div class=\"buttons\">{}</div></div>\
         <p class=\"item-meta\">{}@{} port {} · {} · spaces: {spaces}</p><p class=\"{}\">{}</p>",
        if h.blocked { "bad" } else { "ok" },
        esc(&h.name),
        rename_dialog(c, &format!("/host/{n}/rename"), "machine", "new", &h.name, "", ""),
        esc(&h.user),
        h.address,
        h.port,
        h.os,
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
        "<details class=\"more\"{}><summary>On macOS or Windows</summary>\
         <p><b>macOS</b>: turn on Remote Login (System Settings → General → Sharing), then add the line as \
         above.</p><p><b>Windows</b>: first install OpenSSH Server and start it, in PowerShell as administrator \
         (the install can take several minutes; the last part lets only your tailnet reach port 22):</p>{}\
         <p class=\"hint\">Where that fails (no Windows Update), install the MSI from \
         <a href=\"https://github.com/PowerShell/Win32-OpenSSH/releases\" target=\"_blank\" \
         rel=\"noopener noreferrer\">Win32-OpenSSH's releases</a> instead.</p>\
         <p>Then, if {user} is an administrator, its key goes in a file of its own (made when sshd first \
         starts): run this in PowerShell as administrator:</p>{}\
         <p class=\"hint\">Otherwise, as {user}, in PowerShell:</p>{}\
         <p class=\"hint\">On macOS and Windows its spaces log in as {user}, with all it may do: logins of each \
         space's own are for Linux machines. Check login tells blackthorn which it is (and on Windows, whether \
         commands run in cmd.exe or PowerShell).</p></details>",
        if h.os == crate::state::Os::Linux { "" } else { " open" },
        copyable(
            "keywinsshd",
            "Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0; Start-Service sshd; \
             Set-Service sshd -StartupType Automatic; New-NetFirewallRule -Name sshd-tailnet -DisplayName \
             'OpenSSH (tailnet)' -Direction Inbound -Protocol TCP -LocalPort 22 -RemoteAddress 100.64.0.0/10 \
             -Action Allow"
        ),
        copyable("keywinadmin", &win_admin),
        copyable("keywinuser", &win_user),
        user = esc(&h.user)
    );
    b.push_str(&format!(
        "<section class=\"card\"><h2>Key</h2><p>blackthorn logs in to {} with its own key. Put this line in \
         <code>~{}/.ssh/authorized_keys</code> there:</p>{}\
         <p class=\"hint\">Or run this on {} as {}:</p>{}{others}<div class=\"buttons\">{}{}</div></section>",
        esc(&h.name),
        esc(&h.user),
        copyable("keyline", &line),
        esc(&h.name),
        esc(&h.user),
        copyable("keycmd", &install),
        button(c, &format!("/host/{n}/check"), "Check login", "primary", ""),
        button(c, &format!("/host/{n}/rescan"), "Check its host keys again", "", "")
    ));
    b.push_str(&logins_card(c, h));
    b.push_str("<section class=\"row\">");
    b.push_str(&format!(
        "<section class=\"card\"><h2>Address</h2><p>Moved {name} to another network, such as its tailnet \
         address? Its spaces stay. blackthorn first checks that the machine at the new address is {name}: \
         it must show the host keys recorded for it.</p><form method=\"post\" action=\"/host/{n}/move-scan\" class=\"stack\">{}\
         <div class=\"fields\"><label>Login <input name=\"target\" value=\"{}\" required></label>\
         <label class=\"narrow\">Port <input name=\"port\" value=\"{}\" inputmode=\"numeric\"></label></div>\
         <div><button>Next: check it is the right machine</button></div></form></section>",
        csrf(c),
        esc(&format!("{}@{}", h.user, h.address)),
        h.port,
        name = esc(&h.name),
    ));
    if h.blocked {
        b.push_str(&format!(
            "<section class=\"card attention\"><h2>Blocked</h2><p>No space can reach {} until you unblock it{}.</p>{}</section>",
            esc(&h.name),
            if h.status.contains(" for ") { " or the time runs out" } else { "" },
            button(c, &format!("/host/{n}/unblock"), "Unblock now", "primary", "")
        ));
    } else {
        b.push_str(&format!(
            "<section class=\"card\"><h2>Block</h2><p>Cut every space off from {} now, including open \
             connections.</p><form method=\"post\" action=\"/host/{n}/block\" class=\"stack\">{}<div class=\"fields\">{}<label>Reason \
             <input name=\"reason\" placeholder=\"optional\"></label></div><div><button class=\"danger\">Block</button></div></form></section>",
            esc(&h.name),
            csrf(c),
            duration_select(&["15m", "1h", "4h", "1d"], "1h", true).replace("value=\"forever\"", "value=\"\"")
        ));
    }
    b.push_str(&format!(
        "<section class=\"card danger\"><h2>Remove</h2><p>Forget {} and delete its key. Delete its spaces first.</p>\
         <form method=\"post\" action=\"/host/{n}/rm\" class=\"stack\" data-confirm=\"Remove machine {}?\">{}{}\
         <button class=\"danger\">Remove machine</button></form></section></section>",
        esc(&h.name),
        esc(&h.name),
        csrf(c),
        code_field()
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
            "<p class=\"hint\">SSH certificates: not here{}. The spaces log in with keys of their own.</p>",
            h.ca_problem
                .as_ref()
                .map(|p| format!(" ({})", esc(p)))
                .unwrap_or_default()
        );
    }
    let key = if h.key_dropped {
        "Only certificates open it: blackthorn's key line is gone.".to_string()
    } else {
        format!(
            "blackthorn's own key line is still in <b>{}</b>'s <code>authorized_keys</code>. Once you remove it, \
             only certificates, good for minutes, open this machine, and nothing kept on the hub does by itself.\
             <form method=\"post\" action=\"/host/{}/drop-key\" class=\"stack\">{}{}\
             <div><button>Remove the key line</button></div></form>",
            esc(&h.user),
            url_encode(&h.name),
            csrf(c),
            code_field()
        )
    };
    format!(
        "<p>SSH certificates: <span class=\"badge ok\">yes</span>. The spaces log in with a key that exists only in \
         memory and a certificate good for ten minutes (<a href=\"/settings#ca\">Settings</a>). {key}</p>"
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
            "Logins of each space's own",
            &format!(
                "<p class=\"hint\">blackthorn logs in to {} as <b>{}</b> (root, or sudo without a password) and: \
                 installs sudo if missing, has sshd read the spaces' key lines from <code>/etc/ssh/blackthorn</code> \
                 (only root writes there), installs the logger that records every command where only root reads it, and \
                 checks for rootless Docker. Then it makes each space's logins. Linux only. Or run it yourself as \
                 root there: <code>sudo thorn host setup {} --print</code>.</p>{}",
                esc(&h.name),
                esc(&h.user),
                esc(&h.name),
                code_field()
            ),
            "Set up",
        )
    };
    let mut b = String::new();
    if h.os != crate::state::Os::Linux && h.setup.is_none() {
        b.push_str(&format!(
            "<p>{} runs {}: its spaces log in as <b>{}</b>, the login blackthorn was given, with all it may do \
             (its files, its keys, sudo if it may use it without a password). Logins of each space's own \
             (read-only, user, root for a time) are for Linux machines.</p><p class=\"hint\">A login made for \
             blackthorn alone, with only what its spaces need, keeps the rest of the machine out of their \
             reach.</p>",
            esc(&h.name),
            h.os,
            esc(&h.user)
        ));
        return format!("<section class=\"card\" id=\"logins\"><h2>Logins</h2>{b}</section>");
    }
    match h.setup {
        Some(t) => {
            b.push_str(&format!(
                "<p>Each space has logins of its own here: <b>bt-&lt;id&gt;</b>, an ordinary user with \
                 <code>/srv/&lt;space&gt;</code> and its own containers (root, when given, through sudo), and \
                 <b>bt-&lt;id&gt;-ro</b>, which reads logs and container status. blackthorn itself logs in as \
                 <b>{}</b>; no space gets that login.</p><p class=\"hint\">Set up {}. Rootless Docker: {}. \
                 Every command the spaces run here is recorded in <code>/var/log/blackthorn/commands.log</code>, which only root reads.</p>",
                esc(&h.user),
                when_utc(t),
                if h.rootless_docker {
                    "yes"
                } else {
                    "no (only Debian and Ubuntu with Docker's packages for now)"
                }
            ));
            b.push_str(&ca_html(c, h));
            if !h.logins.is_empty() {
                let rows: String = h
                    .logins
                    .iter()
                    .map(|(sp, user, tier)| {
                        format!(
                            "<li><a href=\"/space/{}\">{}</a>: {} <span class=\"badge {}\">{tier}</span></li>",
                            url_encode(sp),
                            esc(sp),
                            esc(user),
                            match tier {
                                crate::state::Tier::ReadOnly => "ro",
                                crate::state::Tier::User => "user",
                                crate::state::Tier::Root => "admin",
                            }
                        )
                    })
                    .collect();
                b.push_str(&format!("<ul class=\"plain\">{rows}</ul>"));
            }
            b.push_str(&setup_dialog("Set it up again…", ""));
        }
        None if h.user == "root" => {
            b.push_str(&format!(
                "<p>blackthorn logs in as <b>root</b>, and its spaces do too: they have root or nothing. Set it up \
                 for logins of each space's own: each gets an ordinary user login and a read-only one, and root \
                 only for a time you choose.</p><p class=\"hint\">blackthorn tries this by itself every hour.{}</p>",
                if h.readonly.is_some() {
                    " Its shared read-only login of before goes once each space has its own."
                } else {
                    ""
                }
            ));
            b.push_str(&setup_dialog("Set up…", "primary"));
        }
        None => {
            b.push_str(&format!(
                "<p>blackthorn logs in as <b>{}</b>, and its spaces do too: they can read and change everything that \
                 login can, its SSH keys too, and get no root. A login made for blackthorn alone is safer.</p>\
                 <p class=\"hint\">If {} can use sudo without a password, set it up for logins of each space's \
                 own here. If not, run <code>sudo thorn host setup {} --print</code> on the hub, run what it prints \
                 as root on {} (it also lets blackthorn's key log in as root), then \
                 <code>sudo thorn host setup {} --verify</code>.</p>",
                esc(&h.user),
                esc(&h.user),
                esc(&h.name),
                esc(&h.name),
                esc(&h.name)
            ));
            b.push_str(&setup_dialog("Set up…", ""));
        }
    }
    if let Some(p) = &h.clock {
        b.push_str(&format!("<p class=\"t-bad\">{}</p>", esc(&capital(p))));
    }
    if let Some(p) = &h.problem {
        b.push_str(&format!(
            "<p class=\"t-bad\">Setting it up failed: {}</p>",
            esc(p)
        ));
    }
    if !h.pending.is_empty() {
        b.push_str(&format!(
            "<p class=\"t-bad\">Still to do here, once it can be reached (tried every minute): {}.</p>",
            esc(&h.pending.join("; "))
        ));
    }
    format!("<section class=\"card\" id=\"logins\"><h2>Logins</h2>{b}</section>")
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
                let mut m = format!("{name} is set up for logins of each space's own");
                if !d.report.is_empty() {
                    m.push_str(&format!(" ({})", d.report.join("; ")));
                }
                if !d.waiting.is_empty() {
                    m.push_str(&format!(
                        ". Not made yet for: {} (tried again every minute)",
                        d.waiting.join(", ")
                    ));
                }
                m
            }),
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
            .map(|_| format!("{name} now takes only certificates from blackthorn")),
        ),
        "check" => back(
            &here,
            get::<String>(c, Op::HostCheck { name: name.into() })
                .map(|os| format!("blackthorn can log in to {name} ({os})")),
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
                Some(u) => format!("blocked until {} UTC", crate::ops::rfc3339(u)),
                None => "blocked until you unblock it".into(),
            }),
        ),
        "unblock" => back(
            &here,
            get::<serde_json::Value>(c, Op::HostUnblock { name: name.into() })
                .map(|_| "unblocked".into()),
        ),
        "rescan" => match get::<(Scan, bool)>(c, Op::HostRescan { name: name.into() }) {
            Ok((_, false)) => back(&here, Ok("host keys unchanged".into())),
            Ok((scan, true)) => {
                let b = format!(
                    "<p class=\"flash err\">{}'s host keys changed. If you did not reinstall it or regenerate \
                     its keys, stop here.</p>{}",
                    esc(name),
                    keys_confirm(
                        c,
                        name,
                        &scan,
                        &format!("{here}/rescan-confirm"),
                        "",
                        "save the new keys",
                        &here
                    )
                );
                Reply::Html(200, page(c, "Host keys changed", &b, &Flash::default()))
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
            .map(|_| "new host keys saved".into()),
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
                        &format!("move {name}"),
                        &here,
                    );
                    Reply::Html(200, page(c, "Check the machine", &b, &Flash::default()))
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
                "moved; replace its key line on the machine with the one below, then press Check"
                    .into()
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
                    Ok(format!("renamed; its spaces now reach it as ssh {new}")),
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
                Ok(format!(
                    "removed {name}; delete its key line from its authorized_keys"
                )),
            ),
            Err(e) => back(&here, Err(e)),
        },
        _ => back(&here, Err("unknown action".into())),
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
    let check_again = button(c, "/update/check", "Check again", "link", "");
    let body = if u.running {
        "<p>An update is running right now; this page comes back in a minute.</p>".to_string()
    } else if let Some(e) = &u.error {
        format!(
            "<p>This hub runs <b>v{}</b>. Could not check for a newer release: {} {check_again}</p>",
            esc(&u.current),
            esc(e)
        )
    } else if u.newer {
        format!(
            "<p>This hub runs <b>v{}</b>; <b>{}</b> is out. <a href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">What is new</a></p>\
             <p class=\"hint\">Updating downloads the release's installer from GitHub, checks the new <code>thorn</code> \
             against the release's checksums, and restarts the web UI. Settings, accounts and spaces stay; running \
             chats are not interrupted.</p>\
             <form method=\"post\" action=\"/update\" class=\"stack\">{}{}<div><button class=\"primary\">Update to {}</button></div></form>",
            esc(&u.current),
            esc(u.latest.as_deref().unwrap_or("")),
            esc(u.url.as_deref().unwrap_or(ops::RELEASES)),
            csrf(c),
            code_field(),
            esc(u.latest.as_deref().unwrap_or("")),
        )
    } else {
        format!(
            "<p>This hub runs <b>v{}</b>, the latest release. {check_again}</p>",
            esc(&u.current)
        )
    };
    format!("<section class=\"card\" id=\"update\"><h2>blackthorn version</h2>{body}</section>")
}

fn settings_page(c: &Ctx, flash: &Flash) -> Reply {
    let settings = match get::<Vec<Setting>>(c, Op::ConfigShow) {
        Ok(s) => s,
        Err(e) => {
            return Reply::Html(
                500,
                page(c, "Settings", &format!("<pre>{}</pre>", esc(&e)), flash),
            )
        }
    };
    let peers = get::<Vec<Peer>>(c, Op::TailnetPeers).unwrap_or_default();
    let mut fields = String::new();
    for s in &settings {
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
                 placeholder=\"(empty)\" class=\"list-raw\" autocomplete=\"off\"></div>",
                esc(&s.value)
            ),
            None => format!(
                "<input name=\"{key}\" id=\"{key}\" value=\"{}\" placeholder=\"(empty)\">",
                esc(&s.value)
            ),
        };
        fields.push_str(&format!(
            "<div class=\"setting\"><label for=\"{key}\"><code>{key}</code></label><p class=\"hint\">{}</p>{input}</div>",
            esc(&s.help)
        ));
    }
    let you = c
        .client
        .map(|a| format!(" You are connected from <code>{a}</code>."))
        .unwrap_or_default();
    // What the address picker offers: this device, then the tailnet's.
    let picker = serde_json::json!({
        "you": c.client.map(|a| a.to_string()),
        "peers": peers,
    });
    let peers_note = if peers.is_empty() {
        "<p class=\"hint\">This hub is not on a tailnet (or <code>tailscale</code> is not installed), so the \
         address picker offers only the device you are on.</p>"
            .to_string()
    } else {
        format!(
            "<p class=\"hint\">The address picker lists the {} devices on this hub's tailnet, and whether they are online.</p>",
            peers.len()
        )
    };
    let ts = get::<ops::TailscaleView>(c, Op::TailscaleShow).unwrap_or_default();
    let codex = get::<ops::CodexView>(c, Op::CodexShow).unwrap_or_default();
    let claude = get::<ops::CodexView>(c, Op::ClaudeShow).unwrap_or_default();
    let agy = get::<ops::CodexView>(c, Op::AntigravityShow).unwrap_or_default();
    let ca = ca_card(c);
    let secrets = all_secrets_card(c);
    let b = format!(
        "<h1>Settings</h1>{}{}{}{}{}{}{ca}{secrets}<section class=\"card\"><h2>Network and access</h2><p class=\"hint\">Saved to \
         <code>/etc/blackthorn/config.toml</code> and applied at once.{you} A change that would shut you out is \
         refused.</p>{peers_note}<form method=\"post\" action=\"/settings\" class=\"stack settings\">{}{fields}{}\
         <div><button class=\"primary\">Save</button></div></form></section>\
         <dialog id=\"add-address\" data-picker=\"{}\"><form method=\"dialog\" class=\"stack\">\
         <h2>Add an address</h2><label>Address <input name=\"address\" autocomplete=\"off\" spellcheck=\"false\"></label>\
         <p class=\"dialog-error t-bad\" hidden></p><div class=\"suggest\"></div>\
         <div class=\"buttons\"><button value=\"add\" class=\"primary\">Add</button><button value=\"cancel\" formnovalidate>Cancel</button></div>\
         </form></dialog>\
         <section class=\"card\" id=\"backup\"><h2>Backup</h2><p>On the hub: <code>sudo thorn export FILE</code> \
         saves everything blackthorn keeps (settings, machine keys, accounts, spaces with their Claude logins and \
         chats, what they ran) to one file; <code>sudo thorn import FILE</code> brings it back, on this hub or a new \
         one, with the same version of blackthorn ({}).</p><p class=\"hint\">Only from the hub's own terminal: the \
         file holds every secret here.</p></section>",
        update_card(c),
        claude_card(c, &claude),
        codex_card(c, &codex),
        antigravity_card(c, &agy),
        tailscale_card(c, &ts),
        notify_card(c),
        csrf(c),
        code_field(),
        esc(&picker.to_string()),
        crate::backup::version(),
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
    Reply::Html(200, page_with(c, "Settings", &b, flash, head))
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
                    " <span class=\"badge bad\">seen in a chat</span>"
                } else if v.due {
                    " <span class=\"badge warn\">due</span>"
                } else {
                    ""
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
        "<p>No secrets yet. Set them on a space's page.</p>".to_string()
    } else {
        format!(
            "<div class=\"table-wrap\"><table><thead><tr><th>Space</th><th>Secret</th><th>Machines</th><th>Set</th>\
             <th>Make a new one</th></tr></thead><tbody>{rows}</tbody></table></div>"
        )
    };
    format!(
        "<section class=\"card\" id=\"secrets\"><h2>Secrets</h2><p class=\"hint\">Every secret the hub keeps, sealed \
         with its key in <code>{}</code> (root's). If the hub was broken into, replace each of them, starting with \
         those that can do the most.</p>{body}</section>",
        crate::secrets::MASTER
    )
}

/// SSH certificates: the hub CA, the recovery key, the machines.
fn ca_card(c: &Ctx) -> String {
    let st = match get::<crate::ca::Status>(c, Op::CaShow) {
        Ok(s) => s,
        Err(e) => return format!("<section class=\"card\" id=\"ca\"><h2>SSH certificates</h2><p class=\"t-bad\">{}</p></section>", esc(&e)),
    };
    let machines = if st.trusting.is_empty() && st.not.is_empty() {
        "<p>No machine is set up yet.</p>".to_string()
    } else {
        let mut m = String::new();
        if !st.trusting.is_empty() {
            m.push_str(&format!(
                "<p>Trusted by {}.</p>",
                esc(&st.trusting.join(", "))
            ));
        }
        for (n, why) in &st.not {
            m.push_str(&format!(
                "<p class=\"hint\">Not on <a href=\"/host/{}\">{}</a>: {}.</p>",
                url_encode(n),
                esc(n),
                esc(why)
            ));
        }
        m
    };
    let recovery = match &st.recovery {
        Some(fp) => format!(
            "<p>Recovery key: <code>{}</code>. Keep it away from this hub. Making a new one retires it.</p>\
             <form method=\"post\" action=\"/ca/recovery\" class=\"stack\">{}<input type=\"hidden\" name=\"replace\" value=\"1\">{}\
             <div><button>Make a new recovery key</button></div></form>",
            esc(fp),
            csrf(c),
            code_field()
        ),
        None => format!(
            "<p class=\"t-warn\">No recovery key yet. Without one, a hub that was broken into can only be replaced \
             by setting up each machine again by hand.</p>\
             <form method=\"post\" action=\"/ca/recovery\" class=\"stack\">{}{}\
             <div><button class=\"primary\">Make the recovery key</button></div></form>",
            csrf(c),
            code_field()
        ),
    };
    let latest = if st.latest.is_empty() {
        String::new()
    } else {
        format!(
            "<details><summary>Latest certificates</summary><pre>{}</pre></details>",
            esc(&st.latest.join("\n"))
        )
    };
    format!(
        "<section class=\"card\" id=\"ca\"><h2>SSH certificates</h2><p class=\"hint\">Set-up machines trust \
         blackthorn's certificate authority instead of each of its keys. A space's key exists only in memory, with a \
         certificate good for ten minutes, renewed while it may work there; each certificate's serial is in the \
         machine's sshd log and in <code>{}</code>.</p><p>Hub CA: <code>{}</code></p>{machines}{recovery}{latest}</section>",
        crate::ca::CERT_LOG,
        esc(&st.hub),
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
            "<p>Installing {what} right now; this page refreshes until it is done.</p>"
        );
    }
    let now = match &v.version {
        Some(ver) => format!("<p>Installed: <b>{}</b>.</p>", esc(ver)),
        None => format!("<p>Not installed. {none}</p>"),
    };
    let failed = if v.failed {
        format!("<p class=\"t-bad\">The last install failed; see <code>journalctl -u {unit}</code> on the hub.</p>")
    } else {
        String::new()
    };
    format!(
        "{now}{failed}<form method=\"post\" action=\"{action}\" class=\"stack\">{}{}<div><button{}>{} {what}</button></div></form>",
        csrf(c),
        code_field(),
        if v.version.is_none() { " class=\"primary\"" } else { "" },
        if v.version.is_some() { "Update" } else { "Install" },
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
        "Spaces can run Claude once it is.",
    );
    format!(
        "<section class=\"card\" id=\"claude\"><h2>Claude Code</h2><p class=\"hint\">Anthropic's coding agent, \
         what spaces run unless they run Codex. It is installed with Anthropic's own installer, then copied to \
         <code>/usr/local/bin/claude</code>, where spaces can run it but not change it; new Claude sessions use a \
         new version, running ones once their space restarts. Each Claude space signs in on its own.</p>{state}</section>"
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
        "Spaces can run Antigravity once it is.",
    );
    format!(
        "<section class=\"card\" id=\"antigravity\"><h2>Antigravity</h2><p class=\"hint\">Google's coding \
         agent (the Antigravity CLI, <code>agy</code>; it replaces Gemini CLI, which Google no longer serves to \
         personal accounts). It runs behind the hub's bridge (the Agent Client Protocol), so its chats are on this \
         web page. Installing it fetches Google's build, checked against the SHA-512 Google lists, into \
         <code>/opt/antigravity</code>, where spaces can run it but not change it; spaces use a new version once \
         restarted. Each Antigravity space signs in on its own, with a Google account or a Gemini API \
         key.</p>{state}</section>"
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
        "Spaces can run Codex once it is.",
    );
    format!(
        "<section class=\"card\" id=\"codex\"><h2>Codex</h2><p class=\"hint\">OpenAI's coding agent, for spaces \
         that run it instead of Claude Code. It is installed with OpenAI's own installer into <code>/opt/codex</code>, \
         where spaces can run it but not change it; spaces use a new version once restarted. Each Codex space signs in \
         on its own, with a ChatGPT account or an OpenAI API key.</p>{state}</section>"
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
            "<p><span class=\"badge\">{}</span> This page refreshes by itself.</p>",
            esc(b)
        ));
    }
    if !v.installed {
        body.push_str("<p>Tailscale is not installed on this hub.</p>");
        if v.busy.is_none() {
            body.push_str(&action(
                "install",
                "Install Tailscale",
                "Install Tailscale",
                "Runs Tailscale's own installer (https://tailscale.com/install.sh), which adds its package \
                 repository for this system and installs it. Then sign in.",
            ));
        }
    } else {
        let state = match v.state.as_str() {
            "Running" => "<span class=\"t-ok\">on the tailnet</span>".to_string(),
            "NeedsLogin" => "<span class=\"t-bad\">needs to sign in</span>".to_string(),
            "NeedsMachineAuth" => {
                "<span class=\"t-bad\">waiting for an admin to approve it</span>".to_string()
            }
            "Stopped" => "<span class=\"t-bad\">stopped</span>".to_string(),
            "" => "<span class=\"t-bad\">not answering (is tailscaled running?)</span>".to_string(),
            s => esc(s),
        };
        let mut rows = vec![
            ("Version", esc(v.version.as_deref().unwrap_or("?"))),
            ("State", state),
        ];
        if let Some(n) = &v.name {
            rows.push(("Name", format!("<code>{}</code>", esc(n))));
        }
        if !v.ips.is_empty() {
            let ips: Vec<String> = v.ips.iter().map(|a| format!("<code>{a}</code>")).collect();
            rows.push(("Addresses", ips.join(" ")));
        }
        if let Some(t) = &v.tailnet {
            rows.push((
                "Tailnet",
                format!(
                    "{} · coordinated by {}",
                    esc(t),
                    esc(v.control.as_deref().unwrap_or("?"))
                ),
            ));
        }
        if v.state == "Running" {
            rows.push(("Devices", format!("{} ({} online)", v.peers, v.online)));
        }
        body.push_str("<dl class=\"facts\">");
        for (k, val) in rows {
            body.push_str(&format!("<dt>{k}</dt><dd>{val}</dd>"));
        }
        body.push_str("</dl>");
        if let Some(u) = &v.auth_url {
            body.push_str(&format!(
                "<p>Sign the hub in: {} (log in with your Tailscale account; this page shows it once it is done).</p>",
                link(u, "open the sign-in page")
            ));
        } else if v.state != "Running" && v.busy.is_none() {
            body.push_str(&action(
                "up",
                "Sign in to Tailscale",
                "Sign the hub in to Tailscale",
                "Joins the hub to your tailnet on Tailscale's own coordination server: a sign-in link shows \
                 here. The hub keeps its own DNS settings.",
            ));
        }
        if v.state == "Running" {
            let mut links = Vec::new();
            match v.web_url() {
                Some(u) => {
                    links.push(link(&u, "Tailscale's web interface"));
                    body.push_str(
                        "<p>Tailscale's web interface is on, for the devices allowed to manage the hub \
                         (<code>inbound.admin_from</code>).</p>",
                    );
                    body.push_str(&action(
                        "web-off",
                        "Turn it off",
                        "Turn off Tailscale's web interface",
                        "Port 5252 on the hub's tailnet address stops answering.",
                    ));
                }
                None => {
                    body.push_str(
                        "<p>Tailscale's own web interface (this device's Tailscale settings: exit node, subnet \
                         routes, sign out) is off.</p>",
                    );
                    body.push_str(&action(
                        "web-on",
                        "Turn on its web interface",
                        "Turn on Tailscale's web interface",
                        "It answers on port 5252 of the hub's tailnet address, to the devices allowed to manage \
                         the hub; changing settings there asks you to sign in to Tailscale again.",
                    ));
                }
            }
            if let Some(u) = v.console_url() {
                links.push(link(u, "Tailscale admin console"));
            }
            if !links.is_empty() {
                body.push_str(&format!("<p>{}</p>", links.join(" · ")));
            }
        }
    }
    if !v.log.is_empty() && (v.busy.is_some() || v.state != "Running") {
        body.push_str(&format!(
            "<details{}><summary>Last output</summary><pre class=\"wrap\">{}</pre></details>",
            if v.busy.is_some() { " open" } else { "" },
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
            "<p>On: messages go to <code>{}</code>{}. Subscribe to that topic in the ntfy app.</p>{}",
            esc(&v.url),
            if v.token { " with an access token" } else { "" },
            button(c, "/notify/test", "Send a test", "", "")
        )
    } else {
        "<p>Off.</p>".to_string()
    };
    let suggested = format!("https://ntfy.sh/{}", crate::notify::random_topic());
    format!(
        "<section class=\"card\" id=\"notify\"><h2>Notifications</h2><p class=\"hint\">Pushed to your phone with \
         <a href=\"https://ntfy.sh\" target=\"_blank\" rel=\"noopener noreferrer\">ntfy</a> when a managed machine tries to \
         connect to the hub, a space fails or needs to sign in again, a block or root time ends, or a new release is out. \
         Use ntfy.sh with a topic nobody can guess, or your own ntfy server. Messages carry names, never secrets.</p>\
         {status}<form method=\"post\" action=\"/notify\" class=\"stack\">{}\
         <label>Topic URL <input name=\"url\" value=\"{}\" placeholder=\"{}\" autocomplete=\"off\" spellcheck=\"false\"></label>\
         <p class=\"hint\">Empty turns notifications off. A fresh random topic: <code>{}</code></p>\
         <label>Access token, for a protected topic <input name=\"token\" type=\"password\" autocomplete=\"off\" \
         placeholder=\"{}\"></label>{}{}<div><button class=\"primary\">Save</button></div></form></section>",
        csrf(c),
        esc(&v.url),
        esc(&suggested),
        esc(&suggested),
        if v.token { "(kept unless you type a new one)" } else { "(optional)" },
        if v.token {
            "<label class=\"check\"><input type=\"checkbox\" name=\"clear_token\"> Remove the access token</label>"
        } else {
            ""
        },
        code_field()
    )
}

fn updating_page(c: &Ctx, tag: &str) -> Reply {
    let b = format!(
        "<section class=\"card narrow\"><h1>Updating to {}</h1><p>The installer is running on the hub. The web UI \
         restarts on the way, so this page reloads by itself in about a minute.</p>\
         <p class=\"hint\">On the hub you can follow it with <code>journalctl -u {} -f</code>.</p></section>",
        esc(tag),
        ops::UPDATE_UNIT
    );
    Reply::Html(
        200,
        page_with(
            c,
            "Updating",
            &b,
            &Flash::default(),
            "<meta http-equiv=\"refresh\" content=\"45;url=/settings#update\">",
        ),
    )
}

fn passkeys_card(c: &Ctx, acct: &serde_json::Value) -> String {
    if acct["https"].as_bool() != Some(true) {
        return "<section class=\"card\" id=\"passkeys\"><h2>Passkeys and security keys</h2><p>They need the web UI on \
                HTTPS, under a name such as <code>blackthorn.example.com</code>. On the hub: \
                <code>sudo thorn web https --help</code>.</p></section>"
            .to_string();
    }
    let now = crate::state::now();
    let mut rows = String::new();
    for p in acct["passkeys"].as_array().into_iter().flatten() {
        let id = p["id"].as_str().unwrap_or("");
        let added = p["added"].as_u64().unwrap_or(0);
        rows.push_str(&format!(
            "<li class=\"chat\"><div class=\"chat-main\"><span class=\"chat-title\">{}</span>\
             <span class=\"item-meta\">added {}</span></div><div class=\"chat-actions\">\
             <details class=\"pop\"><summary class=\"btn\">Remove</summary><form method=\"post\" action=\"/account/passkey-rm\" \
             class=\"stack pop-body\">{}<input type=\"hidden\" name=\"id\" value=\"{}\"><h2>Remove passkey {}</h2>{}\
             <div class=\"buttons\"><button class=\"danger\">Remove</button><button type=\"button\" class=\"link\" data-close hidden>Cancel</button></div>\
             </form></details></div></li>",
            esc(p["name"].as_str().unwrap_or("")),
            ago(now.saturating_sub(added)),
            csrf(c),
            esc(id),
            esc(p["name"].as_str().unwrap_or("")),
            code_field()
        ));
    }
    format!(
        "<section class=\"card\" id=\"passkeys\"><h2>Passkeys and security keys</h2><p class=\"hint\">Log in with \
         your phone's or computer's fingerprint, face or PIN, or a hardware key (with a PIN set), instead of the password \
         and code; and confirm risky actions with it instead of a code.</p>{}\
         <form method=\"post\" action=\"/account/passkey-add\" class=\"stack passkey-add\">{}\
         <input type=\"hidden\" name=\"answer\"><label>Name <input name=\"name\" required maxlength=\"60\" \
         placeholder=\"iPhone, YubiKey, ...\"></label>{}<p class=\"dialog-error t-bad\" hidden></p>\
         <div><button class=\"primary\">Add a passkey</button></div><noscript>Adding a passkey needs JavaScript.</noscript>\
         </form></section>",
        if rows.is_empty() {
            "<p>None yet.</p>".to_string()
        } else {
            format!("<ul class=\"chats\">{rows}</ul>")
        },
        csrf(c),
        code_field()
    )
}

fn account_page(c: &Ctx, flash: &Flash) -> Reply {
    let acct = get::<serde_json::Value>(c, Op::Account).unwrap_or_default();
    let left = acct["recovery_left"].as_u64().unwrap_or(0);
    let b = format!(
        "<div class=\"page-head\"><h1>Account {}</h1><div class=\"buttons\">{}</div></div><section class=\"row\">\
         <section class=\"card\"><h2>Password</h2><form method=\"post\" action=\"/account/password\" class=\"stack\">{}\
         <label>Current password <input name=\"current\" type=\"password\" autocomplete=\"current-password\" required></label>\
         <label>New password (12+ characters) <input name=\"new\" type=\"password\" autocomplete=\"new-password\" minlength=\"12\" required></label>\
         <label>New password again <input name=\"again\" type=\"password\" autocomplete=\"new-password\" minlength=\"12\" required></label>\
         {}<div><button class=\"primary\">Change password</button></div></form></section>\
         <section class=\"card\"><h2>Authenticator app</h2><p>Moving to a new phone, or worried the old one leaked? \
         Set up a new authenticator: the old one stops working once the new one is confirmed, and you get new \
         recovery codes.</p><p class=\"hint\">{left} recovery code(s) left.</p>\
         <form method=\"post\" action=\"/account/totp-begin\" class=\"stack\">{}\
         <label>Code from your current authenticator <input name=\"code\" inputmode=\"numeric\" autocomplete=\"one-time-code\" \
         pattern=\"[0-9]{{6}}\" maxlength=\"6\" required class=\"code\"></label>\
         <div><button>Set up a new authenticator</button></div></form></section></section>{}{}\
         <p class=\"hint\">Accounts are added and removed on the hub itself: <code>sudo thorn web user add &lt;name&gt;</code>, \
         <code>sudo thorn web user rm &lt;name&gt;</code>.</p>",
        esc(&c.user),
        rename_dialog(c, "/account/rename", "account", "new", &c.user, "", ""),
        csrf(c),
        code_field(),
        csrf(c),
        passkeys_card(c, &acct),
        sessions_card(c),
    );
    Reply::Html(200, page(c, "Account", &b, flash))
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
                "<section class=\"card\" id=\"sessions\"><h2>Logins</h2><p class=\"t-bad\">{}</p></section>",
                esc(&e)
            )
        }
    };
    let now = crate::state::now();
    let mut rows = String::new();
    for x in &list {
        let what = if x.chat {
            "may type into chats".to_string()
        } else {
            format!(
                "logged in with a {}",
                if x.how == "passkey" {
                    "passkey"
                } else {
                    "password and code"
                }
            )
        };
        let ip = |a: &Option<IpAddr>| a.map(|a| a.to_string()).unwrap_or_else(|| "?".into());
        let from = if x.ip != x.login_ip {
            format!("{} (logged in from {})", ip(&x.ip), ip(&x.login_ip))
        } else {
            ip(&x.ip)
        };
        let end = format!(
            "<form method=\"post\" action=\"/account/session-end\" class=\"inline\" data-confirm=\"{}\">{}\
             <input type=\"hidden\" name=\"id\" value=\"{}\"><button class=\"link danger-text\">{}</button></form>",
            if x.current && !x.chat {
                "Log out this browser?"
            } else if x.chat {
                "This browser will need the password and a code again to type into chats. End it?"
            } else {
                "End this login? That browser goes back to the login page."
            },
            csrf(c),
            esc(&x.id),
            if x.current && !x.chat { "Log out" } else { "End" }
        );
        rows.push_str(&format!(
            "<li class=\"chat\"><div class=\"chat-main\"><span class=\"chat-title\">{} on {} <span class=\"hint\">({})</span>{}</span>\
             <span class=\"item-meta\">{what} · from {} · since {} · last used {} · ends {}</span>\
             <span class=\"item-meta\" title=\"{}\"><code>{}</code></span></div>\
             <div class=\"chat-actions\">{end}</div></li>",
            esc(&x.browser),
            esc(&x.os),
            esc(&x.device),
            if x.current { " <span class=\"badge\">this browser</span>" } else { "" },
            esc(&from),
            when(x.created),
            if now.saturating_sub(x.last_seen) < 60 { "just now".to_string() } else { ago(now.saturating_sub(x.last_seen)) },
            when(x.expires),
            esc(&x.agent),
            esc(&x.id),
        ));
    }
    let others = list.iter().any(|x| !x.current);
    format!(
        "<section class=\"card\" id=\"sessions\"><div class=\"page-head\"><h2>Logins</h2>{}</div>\
         <p class=\"hint\">Where this account is logged in, and the browsers that may type into chats. A login ends \
         after <code>web.idle_minutes</code> without use (if <code>web.idle_logout</code> is on), or \
         <code>web.session_hours</code> after it began (Settings).</p>{}</section>",
        if others {
            format!(
                "<form method=\"post\" action=\"/account/session-end-others\" class=\"inline\" \
                 data-confirm=\"End every login and chat unlock but this browser's?\">{}<button>End all others</button></form>",
                csrf(c)
            )
        } else {
            String::new()
        },
        if rows.is_empty() {
            "<p>None.</p>".to_string()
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
            back("/account#sessions", r.map(|_| "ended".into()))
        }
        "session-end-others" => back(
            "/account#sessions",
            get::<serde_json::Value>(c, Op::SessionEndOthers)
                .map(|_| "every other login ended".into()),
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
                Err(_) => Err("the browser gave no passkey (it needs JavaScript and HTTPS)".into()),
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
            .map(|n| format!("you are now {n}; log in with that name from now on")),
        ),
        "password" => {
            if f(form, "new") != f(form, "again") {
                return back("/account", Err("the two new passwords differ".into()));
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
                    "<section class=\"card narrow\"><h1>New authenticator</h1><ol class=\"steps\">\
                     <li>Scan this with your authenticator app:<div class=\"qr\">{qr}</div>\
                     <p class=\"hint\">or enter this key by hand:</p>{}</li>\
                     <li><form method=\"post\" action=\"/account/totp-finish\" class=\"stack\">{}\
                     <label>The code the app now shows for blackthorn <input name=\"code\" inputmode=\"numeric\" \
                     autocomplete=\"one-time-code\" pattern=\"[0-9]{{6}}\" maxlength=\"6\" required class=\"code\"></label>\
                     <button class=\"primary\">Confirm</button></form></li></ol>\
                     <p class=\"hint\">Until you confirm, your current authenticator keeps working. This expires in 10 minutes.</p>\
                     <p><a href=\"/account\">Cancel</a></p></section>",
                    copyable("totpkey", secret),
                    csrf(c),
                );
                Reply::Html(200, page(c, "New authenticator", &b, &Flash::default()))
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
                    "<section class=\"card narrow\"><h1>New authenticator confirmed</h1><p>From now on log in with \
                     the new one. Your other logins ended.</p><p>Your new recovery codes: each works once instead \
                     of a code, if you lose the phone. Write them down now; they are not shown again.</p>{}\
                     <p><a class=\"btn primary\" href=\"/account\">Done</a></p></section>",
                    copyable("codes", &codes.join("\n"))
                );
                Reply::Html(200, page(c, "Recovery codes", &b, &Flash::default()))
            }
            Err(e) if e.starts_with("start again") => back("/account", Err(e)),
            Err(e) => {
                let b = format!(
                    "<section class=\"card narrow\"><h1>New authenticator</h1>\
                     <form method=\"post\" action=\"/account/totp-finish\" class=\"stack\">{}\
                     <label>The code the app now shows for blackthorn <input name=\"code\" inputmode=\"numeric\" \
                     autocomplete=\"one-time-code\" pattern=\"[0-9]{{6}}\" maxlength=\"6\" required class=\"code\" autofocus></label>\
                     <button class=\"primary\">Confirm</button></form><p><a href=\"/account\">Cancel</a></p></section>",
                    csrf(c)
                );
                let flash = Flash {
                    ok: None,
                    err: Some(e),
                };
                Reply::Html(200, page(c, "New authenticator", &b, &flash))
            }
        },
        _ => back("/account", Err("unknown action".into())),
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
        return back("/settings", Ok("nothing changed".into()));
    }
    let r = get::<ConfigChange>(
        c,
        Op::ConfigSet {
            changes,
            code: f(form, "code").into(),
        },
    );
    back(
        "/settings",
        r.map(|r| match r.web_moved {
            Some(urls) => format!(
                "saved {}; the web UI moves to {} in a few seconds",
                r.changed.join(", "),
                urls.join(" ")
            ),
            None => format!("saved {}", r.changed.join(", ")),
        }),
    )
}

/// Every chat of the spaces the account may see: newest first, each with
/// its space and machine; and a new one, in a space you choose.
fn chats_page(c: &Ctx, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, "Chats", flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let claude: Vec<&SpaceView> = o
        .spaces
        .iter()
        .filter(|s| s.has(crate::config::CLAUDE))
        .collect();
    let codex: Vec<&SpaceView> = o.spaces.iter().filter(|s| s.bridged.is_some()).collect();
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
                        "(no name yet)".to_string()
                    } else {
                        ch.title
                    },
                    ch.modified,
                    if ch.running { "ok" } else { "idle" },
                    format!(
                        "Claude · {}",
                        if ch.running { "running" } else { "not running" }
                    ),
                )
            })),
            Err(e) => error(s, &e),
        }
    }
    for s in codex
        .iter()
        .filter(|s| s.bridged_agent().is_some_and(|a| a.state == "running"))
    {
        let who = crate::config::agent_title(s.bridged.as_deref().unwrap_or(""));
        match get::<Vec<crate::codex::Chat>>(
            c,
            Op::CodexChats {
                name: s.name.clone(),
            },
        ) {
            Ok(v) => rows.extend(v.into_iter().map(|ch| {
                let label = crate::codex::state_label(&ch.state);
                (
                    *s,
                    format!(
                        "/space/{}/codex/{}",
                        url_encode(&s.name),
                        url_encode(&ch.id)
                    ),
                    if ch.title.is_empty() {
                        "(no message yet)".to_string()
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
                    format!("{who} · {}", if label.is_empty() { "ready" } else { label }),
                )
            })),
            Err(e) => error(s, &e),
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.3));
    let mut b = String::from("<h1>Chats</h1>");
    let usable = |list: &[&SpaceView]| -> String {
        list.iter()
            .filter(|s| s.level.map_or(true, |l| l >= crate::state::Level::Use))
            .map(|s| {
                format!(
                    "<option value=\"{}\">{} (on {})</option>",
                    esc(&s.name),
                    esc(&s.name),
                    esc(&s.hosts_text())
                )
            })
            .collect()
    };
    let (claude_opts, codex_opts) = (usable(&claude), usable(&codex));
    if claude_opts.is_empty() && codex_opts.is_empty() {
        b.push_str("<p class=\"hint\">No space here can have chats yet: make a Claude, Codex or Antigravity space under <a href=\"/spaces\">Spaces</a>.</p>");
    }
    if !claude_opts.is_empty() {
        b.push_str(&format!(
            "<details class=\"card add\"{}><summary>+ New Claude chat</summary><form method=\"post\" action=\"/chats\" class=\"stack\">{}\
             <label>Space <select name=\"space\" required>{claude_opts}</select></label>{}\
             <div><button class=\"primary\">Start chat</button></div></form></details>",
            if rows.is_empty() { " open" } else { "" },
            csrf(c),
            new_chat_fields(crate::config::CLAUDE, c.chat),
        ));
    }
    if !codex_opts.is_empty() {
        let mut kinds: Vec<&str> = codex.iter().filter_map(|s| s.bridged.as_deref()).collect();
        kinds.sort_unstable();
        kinds.dedup();
        let whos: Vec<String> = kinds
            .iter()
            .map(|a| crate::config::agent_title(a))
            .collect();
        let one = if kinds.len() == 1 { kinds[0] } else { "" };
        b.push_str(&format!(
            "<details class=\"card add\"{}><summary>+ New {} chat</summary><form method=\"post\" action=\"/chats\" class=\"stack\">{}\
             <input type=\"hidden\" name=\"agent\" value=\"codex\">\
             <label>Space <select name=\"space\" required>{codex_opts}</select></label>{}\
             <div><button class=\"primary\">Start chat</button></div></form></details>",
            if rows.is_empty() { " open" } else { "" },
            esc(&whos.join(" or ")),
            csrf(c),
            new_chat_fields(one, true),
        ));
    }
    b.push_str(&errors);
    if rows.is_empty() {
        b.push_str("<p>No chats yet.</p>");
    } else {
        b.push_str("<div class=\"items\">");
        for (s, href, title, modified, dot, doing) in &rows {
            b.push_str(&format!(
                "<article class=\"item\"><div class=\"item-head\"><span class=\"dot {dot}\"></span>\
                 <a class=\"item-name\" href=\"{}\">{}</a></div>\
                 <p class=\"item-meta\">on {} · space <a href=\"/space/{}\">{}</a> · {} · \
                 last written {}</p></article>",
                esc(href),
                esc(title),
                esc(&s.hosts_text()),
                url_encode(&s.name),
                esc(&s.name),
                esc(doing),
                when(*modified)
            ));
        }
        b.push_str("</div>");
    }
    Reply::Html(200, page(c, "Chats", &b, flash))
}

// ---------------------------------------------------------- Codex chats
//
// Codex spaces have chats of their own (see codex.rs): a list on the space
// page, a page for each chat with what Codex says and does, and what it
// asks to be allowed, answered with buttons.

/// The unlock form for typing into chats from this browser, sent to `to`.
fn unlock_form(c: &Ctx, to: &str, agent: &str) -> String {
    format!(
        "<form method=\"post\" action=\"{}\" class=\"card stack chat-unlock\">{}\
         <h2>Type into chats from this browser</h2><p class=\"hint\">A message here is a message from you, to {agent} \
         that can change your machines. Confirm it is you, once for this browser: it stays unlocked as long as \
         a login lasts (<code>web.session_hours</code>), and the Account page lists it.</p>\
         <label>Password <input name=\"password\" type=\"password\" autocomplete=\"current-password\" required></label>\
         {}<div><button class=\"primary\">Unlock</button></div></form>",
        esc(to),
        csrf(c),
        code_field()
    )
}

fn codex_chats_card(c: &Ctx, s: &SpaceView) -> String {
    let n = url_encode(&s.name);
    let lvl = s.level.unwrap_or(crate::state::Level::Owner);
    let can_use = lvl >= crate::state::Level::Use;
    let agent = s.bridged.clone().unwrap_or_default();
    let who = esc(&crate::config::agent_title(&agent));
    let running = s.bridged_agent().is_some_and(|a| a.state == "running");
    let list = if running {
        get::<Vec<crate::codex::Chat>>(
            c,
            Op::CodexChats {
                name: s.name.clone(),
            },
        )
    } else {
        Ok(Vec::new())
    };
    let now = crate::state::now();
    let rows = match &list {
        Err(e) => format!("<p class=\"t-bad\">{}</p>", esc(e)),
        Ok(v) if v.is_empty() && running => "<p>No chats yet.</p>".to_string(),
        Ok(v) if v.is_empty() => {
            format!("<p class=\"hint\">Start the space to see its chats and talk to {who}.</p>")
        }
        Ok(v) => {
            let rows: String = v
                .iter()
                .map(|ch| {
                    let state = crate::codex::state_label(&ch.state);
                    let badge = match ch.state.as_str() {
                        "" => String::new(),
                        "waiting" => format!("<span class=\"badge warn\">{state}</span>"),
                        "error" => format!("<span class=\"badge bad\">{state}</span>"),
                        _ => format!("<span class=\"badge ok\">{state}</span>"),
                    };
                    format!(
                        "<li class=\"chat\"><div class=\"chat-main\"><a class=\"chat-title\" href=\"/space/{n}/codex/{id}\">{}</a>\
                         <span class=\"item-meta\">{} · <code>{}</code></span></div><div class=\"chat-actions\">{badge}</div></li>",
                        esc(if ch.title.is_empty() { "(no message yet)" } else { ch.title.as_str() }),
                        ago(now.saturating_sub(ch.updated)),
                        esc(&ch.id[..8.min(ch.id.len())]),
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
        unlock_form(c, &format!("/space/{n}/codex-unlock"), &format!("a {who}"))
    } else {
        let models = get::<Vec<crate::codex::Model>>(
            c,
            Op::CodexModels {
                name: s.name.clone(),
            },
        )
        .unwrap_or_default();
        pop_dialog(
            c,
            &format!("/space/{n}/codex-new"),
            "+ New chat",
            "primary",
            "New chat",
            &format!(
                "{}{}<p class=\"hint\">Add files and pictures in the chat, once it has started.</p>",
                new_chat_fields(&agent, true),
                if models.is_empty() {
                    String::new()
                } else {
                    codex_model_picker(&models, "", "", false)
                }
            ),
            "Start chat",
        )
    };
    // The button beside the heading, as for Claude; the unlock form, which
    // comes first, below it.
    let (button, start) = if start.starts_with("<details") {
        (start, String::new())
    } else {
        (String::new(), start)
    };
    format!(
        "<section class=\"card\" id=\"{}\"><div class=\"page-head\"><h2>{}</h2>{button}</div>\
         <p class=\"hint\">Each chat is a conversation of its own. \
         {who} runs commands in the space without asking for most; when it does ask, the chat shows what and waits \
         for your answer.</p>{start}{rows}</section>",
        if s.has(crate::config::CLAUDE) { "codex-chats" } else { "chats" },
        if s.agents.len() > 1 { format!("{who} chats") } else { "Chats".to_string() },
    )
}

/// Remote Control for a Codex space: on or off, a pairing code for a
/// device, and the devices paired.
fn codex_remote_card(c: &Ctx, s: &SpaceView) -> String {
    let n = esc(&s.name);
    let head = "<section class=\"card\" id=\"codex-app\"><h2>Codex app</h2>";
    if !s.codex_remote {
        return format!(
            "{head}<p>Off: Codex's chats are reached from this hub only.</p><p class=\"hint\">Turned on, the \
             Codex app on your phone or computer (signed in to the ChatGPT account this space uses) can start and \
             continue its chats too, once paired with a code from here. It goes through OpenAI's relay: the hub \
             connects out, nothing connects in.</p><div class=\"buttons\"><form method=\"post\" \
             action=\"/space/{n}/codex-remote\" class=\"inline\" data-confirm=\"Turn on Remote Control? Codex \
             restarts, and what it is doing stops.\">{}<input type=\"hidden\" name=\"on\" value=\"on\">\
             <button class=\"primary\">Turn Remote Control on</button></form></div></section>",
            csrf(c)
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
            format!(
                "On: connected. The Codex app lists it as <b>{}</b>, its chats in <code>{}</code>.",
                esc(&r.name),
                esc(&s.rc_name)
            ),
            true,
        ),
        Ok(r) if r.status == "errored" => (
            "On, but Codex could not reach OpenAI's relay; it tries again by itself. Check that the \
             space is signed in with ChatGPT (Remote Control does not work with an API key)."
                .to_string(),
            false,
        ),
        Ok(r) if !r.on => (
            "On, once Codex restarts.".to_string(),
            false,
        ),
        Ok(_) => ("On: connecting…".to_string(), false),
        Err(_) => ("On, while Codex runs (it is not running now).".to_string(), false),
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
                "<details class=\"pop\" open data-once=\"pair-{code}\"><summary class=\"btn primary\">Show the \
                 pairing code</summary><div class=\"pop-body stack\" role=\"dialog\" aria-label=\"Pairing code\">\
                 <h2>Pairing code</h2><p>In the Codex app on the device to pair: <b>Settings › Connections</b>, \
                 add a device, and enter</p><p class=\"pair-code\"><code class=\"big-code\">{code}</code></p>\
                 <p class=\"hint\">It works for {mins} more minute{plural}, for the ChatGPT account this space uses. \
                 Once the app takes it, reload this page: the device shows on the card.</p><div class=\"buttons\">\
                 <button type=\"button\" class=\"primary\" data-close hidden>Done</button></div></div></details>",
                code = esc(&p.code),
                plural = if mins == 1 { "" } else { "s" }
            )
        }
        None => String::new(),
    };
    let devices = match listed {
        Some(Ok(list)) if list.is_empty() => {
            "<p class=\"hint\">No device paired yet.</p>".to_string()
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
                            "not seen yet".to_string()
                        } else {
                            format!("seen {}", ago(now.saturating_sub(d.seen)))
                        },
                        button(
                            c,
                            &format!("/space/{}/codex-unpair", s.name),
                            "Remove",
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
            "<p class=\"hint\">The paired devices could not be read: {}</p>",
            esc(&e)
        ),
        None => String::new(),
    };
    let pair = if !code_html.is_empty() {
        code_html
    } else if connected {
        pop_dialog(
            c,
            &format!("/space/{n}/codex-pair"),
            "Pair a device",
            "primary",
            "Pair a device",
            &format!(
                "<p>Gets a code to enter in the Codex app on your computer or phone (<b>Settings › \
                 Connections</b>, add a device). The app must be signed in to the ChatGPT account this space \
                 uses. The code shows here next and works for a few minutes.</p>{}",
                code_field()
            ),
            "Get a code",
        )
    } else {
        String::new()
    };
    format!(
        "{head}<p>{status}</p>{devices}<div class=\"buttons\">{pair}<form method=\"post\" \
         action=\"/space/{n}/codex-remote\" class=\"inline\" data-confirm=\"Turn off Remote Control? Codex \
         restarts, and the Codex app can no longer reach it.\">{}<input type=\"hidden\" name=\"on\" \
         value=\"off\"><button>Turn Remote Control off</button></form></div></section>",
        csrf(c)
    )
}

/// What a Codex chat says and does, as HTML. Each foldable part has an id,
/// so the page keeps it open when it redraws.
fn codex_items_html(items: &[crate::codex::Item]) -> String {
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
                if it.files.is_empty() {
                    String::new()
                } else {
                    format!(
                        "<div class=\"sent-files\">{}</div>",
                        it.files
                            .iter()
                            .map(|f| format!(
                                "<span class=\"sent-file\">{}{}</span>",
                                if crate::codex::is_picture(f) || f == "picture" {
                                    "🖼 "
                                } else {
                                    "📎 "
                                },
                                esc(f)
                            ))
                            .collect::<String>()
                    )
                }
            )),
            "agent" => out.push_str(&format!(
                "<div class=\"msg assistant\">{}</div>",
                crate::markdown::to_html(&it.text)
            )),
            "plan" => out.push_str(&format!(
                "<div class=\"msg assistant plan\"><p class=\"item-meta\">Plan</p>{}</div>",
                crate::markdown::to_html(&it.text)
            )),
            "reasoning" => out.push_str(&format!(
                "<details class=\"tool thinking\" data-id=\"{id}\"><summary>Thinking</summary>\
                 <div class=\"msg assistant\">{}</div></details>",
                crate::markdown::to_html(&it.text)
            )),
            "command" => {
                let first = it.text.lines().next().unwrap_or("");
                let more = if it.text.lines().nth(1).is_some() { " …" } else { "" };
                let status = match (it.status.as_str(), it.exit) {
                    ("inProgress", _) => "<span class=\"badge ok\">running</span>".to_string(),
                    ("declined", _) => "<span class=\"badge\">declined</span>".to_string(),
                    (_, Some(0)) => String::new(),
                    (_, Some(e)) => format!("<span class=\"badge bad\">exit {e}</span>"),
                    ("failed", None) => "<span class=\"badge bad\">failed</span>".to_string(),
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
                    if it.detail.is_empty() { "(no output)".to_string() } else { esc(&it.detail) }
                ));
            }
            "files" => {
                let lines: Vec<&str> = it.text.lines().collect();
                let summary = match lines.as_slice() {
                    [] => "files".to_string(),
                    [one] => one.to_string(),
                    [first, rest @ ..] => format!("{first} and {} more", rest.len()),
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
                    "declined" => " <span class=\"badge\">declined</span>",
                    "failed" => " <span class=\"badge bad\">failed</span>",
                    "inProgress" => " <span class=\"badge ok\">changing</span>",
                    _ => "",
                };
                out.push_str(&format!(
                    "<details class=\"tool\" data-id=\"{id}\"><summary><span class=\"tool-name\">Edit</span> <code>{}</code>{status}</summary>\
                     <pre class=\"code\">{diff}</pre></details>",
                    esc(&summary)
                ));
            }
            "tool" | "search" => out.push_str(&format!(
                "<details class=\"tool\" data-id=\"{id}\"><summary><span class=\"tool-name\">{}</span> <code>{}</code></summary>\
                 <pre class=\"code\">{}</pre></details>",
                if it.kind == "search" { "Search" } else { "Tool" },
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
    let who = esc(if feed.who.is_empty() {
        "Codex"
    } else {
        &feed.who
    });
    let action = format!("/space/{n}/codex/{}/answer", esc(id));
    let mut out = String::new();
    for a in &feed.asks {
        let what = match a.kind.as_str() {
            "command" => format!("{who} asks to run"),
            "files" => format!("{who} asks to change files"),
            "permissions" => format!("{who} asks for more access"),
            _ => format!("{who} asks"),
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
                            if q.options.is_empty() { "Answer" } else { "Or your own answer" },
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
                 <button name=\"decision\" value=\"accept\" class=\"primary\">Answer</button>\
                 <button name=\"decision\" value=\"decline\">Skip</button></div></form>",
                csrf(c),
                a.key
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
                b("accept", "Allow once", "primary"),
                b("session", "Allow for this chat", ""),
                b("decline", "Decline", ""),
                b("cancel", "Decline and stop", "danger")
            )
        };
        out.push_str(&format!(
            "<div class=\"chat-state asking\"><b>{what}</b>{body}{buttons}</div>"
        ));
    }
    if !feed.asks.is_empty() && !may {
        out.push_str(if c.chat {
            "<p class=\"hint\">Answering needs <b>use</b> of the space.</p>"
        } else {
            "<p class=\"hint\">To answer, unlock this browser below.</p>"
        });
    }
    match feed.state.as_str() {
        "working" => out.push_str(&format!(
            "<div class=\"chat-state busy\"><span class=\"dot\"></span>{who} is working{}</div>",
            if may {
                format!(
                    "<form method=\"post\" action=\"/space/{n}/codex/{}/stop\" class=\"inline codex-stop\">{}\
                     <button>Stop</button></form>",
                    esc(id),
                    csrf(c)
                )
            } else {
                String::new()
            }
        )),
        "error" => out.push_str(&format!(
            "<div class=\"chat-state\">{who} hit an error in this chat; a new message tries again.</div>"
        )),
        _ => {}
    }
    if !feed.notice.is_empty() && !feed.state.is_empty() {
        out.push_str(&format!("<p class=\"hint\">{}</p>", esc(&feed.notice)));
    }
    out
}

fn may_use_level(l: Option<crate::state::Level>) -> bool {
    l.map_or(true, |l| l >= crate::state::Level::Use)
}

fn codex_page(
    c: &Ctx,
    name: &str,
    id: &str,
    query: &HashMap<String, String>,
    flash: &Flash,
) -> Reply {
    let n = url_encode(name);
    if !crate::codex::id_ok(id) {
        return Reply::Html(404, page(c, "Not found", "<h1>Not found</h1>", flash));
    }
    let turns: u32 = query
        .get("turns")
        .and_then(|t| t.parse().ok())
        .unwrap_or(30);
    let feed = match get::<crate::codex::Feed>(
        c,
        Op::CodexFeed {
            name: name.into(),
            id: id.into(),
            since: 0,
            turns,
        },
    ) {
        Ok(f) => f,
        Err(e) => {
            let body = format!(
                "<p><a href=\"/space/{n}#chats\">← {}</a></p><section class=\"card\"><p class=\"t-bad\">{}</p></section>",
                esc(name),
                esc(&e)
            );
            return Reply::Html(404, page(c, "Chat", &body, flash));
        }
    };
    let here = format!("/space/{n}/codex/{}", esc(id));
    let may = may_use_level(feed.level);
    let who = esc(if feed.who.is_empty() {
        "Codex"
    } else {
        &feed.who
    });
    let composer = if !may {
        "<p class=\"hint\">You may read this chat; typing into it needs <b>use</b> of the space.</p>".to_string()
    } else if !c.chat {
        unlock_form(c, &format!("{here}/unlock"), &format!("a {who}"))
    } else {
        let models = get::<Vec<crate::codex::Model>>(c, Op::CodexModels { name: name.into() })
            .unwrap_or_default();
        format!(
            "<form method=\"post\" action=\"{here}/send\" id=\"composer\" class=\"composer\">{}\
             <div id=\"attached\" class=\"attached\"></div>\
             <div class=\"composer-row\">\
             <button type=\"button\" class=\"plus\" id=\"attach\" aria-label=\"Add files or pictures\" \
             title=\"Add files or pictures\" hidden>+</button>\
             <textarea name=\"text\" id=\"chat-text\" rows=\"1\" placeholder=\"Message {who}\"></textarea>\
             <button class=\"primary send\">Send</button></div>\
             <div class=\"composer-foot\">{}</div>\
             <input type=\"file\" id=\"chat-file\" multiple hidden></form>",
            csrf(c),
            codex_model_picker(&models, &feed.model, &feed.effort, true),
        )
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
            "Rename",
            "",
            "Rename this chat",
            &format!(
                "<label>New name <input name=\"title\" value=\"{}\" required maxlength=\"100\" autocomplete=\"off\"></label>",
                esc(&feed.title)
            ),
            "Save",
        )
    } else {
        String::new()
    };
    let archive = if feed
        .level
        .map_or(true, |l| l >= crate::state::Level::Manage)
    {
        format!(
            "<form method=\"post\" action=\"{here}/archive\" class=\"inline\" data-confirm=\"Archive this chat? It is kept; it leaves this list.\">\
             {}<button class=\"link\">Archive</button></form>\
             <form method=\"post\" action=\"{here}/delete\" class=\"inline\" data-confirm=\"Delete this chat for good? \
             It cannot be brought back.\">{}<button class=\"link danger-text\">Delete</button></form>",
            csrf(c),
            csrf(c)
        )
    } else {
        String::new()
    };
    let older = if feed.more {
        format!(
            "<p class=\"older\"><a href=\"{here}?turns={}\">Show earlier messages</a></p>",
            turns.saturating_mul(3).min(500)
        )
    } else {
        String::new()
    };
    let body = format!(
        "<div class=\"codex-page\" data-feed=\"{here}/feed?turns={turns}\" data-version=\"{}\" data-csrf=\"{}\">\
         <div class=\"page-head\"><div><p class=\"crumbs\"><a href=\"/space/{n}#chats\">← {}</a></p>\
         <h1 class=\"chat-h\" id=\"chat-title\">{}</h1></div><div class=\"buttons\">{rename}{archive}{export}<code class=\"hint\">{}</code></div></div>\
         {older}<div class=\"chat-log\" id=\"chat-log\" aria-live=\"polite\" translate=\"no\">{}</div>\
         <div id=\"chat-state\">{}</div>{composer}</div>",
        feed.version,
        esc(&c.csrf),
        esc(name),
        esc(if feed.title.is_empty() { "New chat" } else { feed.title.as_str() }),
        esc(&id[..8]),
        codex_items_html(&feed.items),
        codex_state_html(c, &n, id, &feed),
    );
    let title = if feed.title.is_empty() {
        "Chat".to_string()
    } else {
        feed.title.clone()
    };
    Reply::Html(200, page(c, &title, &body, flash))
}

fn codex_feed(c: &Ctx, name: &str, id: &str, query: &HashMap<String, String>) -> Reply {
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
            id: id.into(),
            since,
            turns,
        },
    ) {
        Ok(f) if f.same => Reply::Json(
            200,
            serde_json::json!({"same": true, "version": f.version}).to_string(),
        ),
        Ok(f) => Reply::Json(
            200,
            serde_json::json!({
                "version": f.version,
                "html": codex_items_html(&f.items),
                "state_html": codex_state_html(c, &url_encode(name), id, &f),
                "state": f.state,
                "title": f.title,
            })
            .to_string(),
        ),
        Err(e) => Reply::Json(400, serde_json::json!({ "error": e }).to_string()),
    }
}

fn codex_post(
    c: &Ctx,
    name: &str,
    id: &str,
    action: &str,
    form: &HashMap<String, String>,
) -> Reply {
    if !crate::codex::id_ok(id) {
        return Reply::Json(404, "{\"error\":\"no such chat\"}".into());
    }
    let n = url_encode(name);
    let here = format!("/space/{n}/codex/{id}");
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
        "send" => answer(
            get(
                c,
                Op::CodexSend {
                    name: name.into(),
                    id: id.into(),
                    text: f(form, "text").into(),
                    with: codex_with(form),
                },
            ),
            "sent",
            &here,
        ),
        "upload" => answer(
            get(
                c,
                Op::CodexUpload {
                    name: name.into(),
                    filename: f(form, "filename").into(),
                    data: f(form, "data").into(),
                },
            ),
            "saved",
            &here,
        ),
        "stop" => answer(
            get(
                c,
                Op::CodexStop {
                    name: name.into(),
                    id: id.into(),
                },
            ),
            "stopped",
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
                        id: id.into(),
                        ask: f(form, "ask").parse().unwrap_or(0),
                        decision: f(form, "decision").into(),
                        answers,
                    },
                ),
                "answered",
                &here,
            )
        }
        "move" => chat_moved(c, name, id, true, form, &here),
        "rename" => answer(
            get(
                c,
                Op::CodexRename {
                    name: name.into(),
                    id: id.into(),
                    title: f(form, "title").into(),
                },
            ),
            "renamed",
            &here,
        ),
        "archive" => answer(
            get(
                c,
                Op::CodexArchive {
                    name: name.into(),
                    id: id.into(),
                },
            ),
            "archived",
            &format!("/space/{n}#chats"),
        ),
        "delete" => answer(
            get(
                c,
                Op::CodexDelete {
                    name: name.into(),
                    id: id.into(),
                },
            ),
            "deleted",
            &format!("/space/{n}#chats"),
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
                format!("{to}{sep}ok=unlocked"),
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
        opts.push_str("<option value=\"\">Default model</option>");
    }
    for m in models {
        opts.push_str(&format!(
            "<option value=\"{}\" data-efforts=\"{}\" data-effort=\"{}\"{}>{}{}</option>",
            esc(&m.id),
            esc(&m.efforts.join(" ")),
            esc(&m.default_effort),
            if live && current.is_some_and(|c| c.id == m.id) && (model.is_empty() || model == m.id)
            {
                " selected"
            } else {
                ""
            },
            esc(&m.name),
            if m.images { "" } else { " (no pictures)" }
        ));
    }
    let efforts: Vec<String> = match current {
        Some(m) if live && !m.efforts.is_empty() => m.efforts.clone(),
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
        "<option value=\"\">Default effort</option>".to_string()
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
        "<div class=\"codex-model\"><label>Model <select name=\"model\" class=\"model-pick\">{opts}</select></label>\
         <label>Effort <select name=\"effort\" class=\"effort-pick\">{eopts}</select></label>{}</div>",
        if live {
            "<span class=\"hint model-note\" hidden>from your next message</span>"
        } else {
            ""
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
    match get::<String>(
        c,
        Op::CodexNew {
            name: name.into(),
            text: f(form, "text").into(),
            with: codex_with(form),
            title: f(form, "title").trim().into(),
        },
    ) {
        Ok(id) if crate::codex::id_ok(&id) => {
            Reply::Redirect(format!("/space/{n}/codex/{id}"), None)
        }
        Ok(_) => back(
            &format!("/space/{n}#chats"),
            Err("Codex did not start a chat".into()),
        ),
        Err(e) => back(&format!("/space/{n}#chats"), Err(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
