//! Logging in, and the account's own page: its password, codes, passkeys and logins.

use super::*;

/// The login page, which goes on to `next`.
pub(super) fn login_url(next: &str, err: Option<&str>) -> String {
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
pub(super) fn no_api_page(c: &Ctx, method: &str) -> Reply {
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

/// The browser has a session that is still good.
pub(super) fn logged_in(token: Option<String>, client: Option<IpAddr>) -> bool {
    token.is_some() && api::call(&request(token, None, client, Op::Whoami)).is_ok_and(|r| r.ok)
}

/// What the API says of a login it refuses, as it says it.
const REFUSED: [&str; 2] = [
    nt("wrong account, password or code"),
    nt(
        "that code was used already, a moment ago: a code works once. Wait for the next one your \
         authenticator shows",
    ),
];

/// A login's error in the page's language, if it is one of `REFUSED`.
fn refusal(err: &str) -> String {
    if REFUSED.contains(&err) {
        t_dyn(err)
    } else {
        err.to_string()
    }
}

pub(super) fn login_page(err: Option<&str>, next: &str) -> Reply {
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
         <form method=\"post\" action=\"/login\" class=\"stack\" data-send-once>{next}\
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
        err: err.map(refusal),
    };
    Reply::Html(200, page(&c, t("Log in"), &body, &flash))
}

/// A WebAuthn challenge for the page's script, as JSON.
pub(super) fn passkey_begin(c: Option<&Ctx>, client: Option<IpAddr>, purpose: &str) -> Reply {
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

pub(super) fn passkey_login_post(form: &HashMap<String, String>, client: Option<IpAddr>) -> Reply {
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

pub(super) fn login_post(form: &HashMap<String, String>, client: Option<IpAddr>) -> Reply {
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

pub(super) fn login_reply(r: Result<Response>, next: &str) -> Reply {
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

pub(super) fn passkeys_card(c: &Ctx, acct: &serde_json::Value) -> String {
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

pub(super) fn account_page(c: &Ctx, flash: &Flash) -> Reply {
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
pub(super) fn when(t: u64) -> String {
    let utc = ops::rfc3339(t);
    format!(
        "<time datetime=\"{utc}\" data-local>{}</time>",
        utc.replace('T', " ")
    )
}

/// The account's logins and chat unlocks, each ended on its own.
pub(super) fn sessions_card(c: &Ctx) -> String {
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

pub(super) fn account_post(c: &Ctx, action: &str, form: &HashMap<String, String>) -> Reply {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_used_code_is_said_in_the_pages_language() {
        // Written out above for the catalogs; the API's own words.
        assert_eq!(REFUSED[1], crate::webauth::CODE_USED);
        use_lang(Some("zh-TW"));
        for e in REFUSED {
            assert_ne!(refusal(e), e);
        }
        // Anything else in the address is shown as it came.
        assert_eq!(refusal("Log in"), "Log in");
        use_lang(None);
    }
}
