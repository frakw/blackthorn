//! What a space's forms do.

use super::*;

pub(super) fn space_post(
    c: &Ctx,
    name: &str,
    action: &str,
    form: &HashMap<String, String>,
) -> Reply {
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
        "codex-new" => bridged_new(c, name, form),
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
            // In a terminal the hub shows: its own page.
            Ok(ops::LoginStarted { shown: true, .. }) => Reply::Redirect(
                format!(
                    "{here}/login{}",
                    agent
                        .as_deref()
                        .map_or(String::new(), |a| format!("?agent={}", url_encode(a)))
                ),
                None,
            ),
            Ok(ops::LoginStarted {
                url,
                code: Some(code),
                ..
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
            Ok(ops::LoginStarted {
                url, code: None, ..
            }) => Reply::Html(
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
        "login-send" => {
            let text = opt(form, "text").or_else(|| form.get("text").cloned().filter(|t| !t.is_empty()));
            let key = opt(form, "key");
            let r = get::<serde_json::Value>(
                c,
                Op::LoginSend {
                    name: name.into(),
                    agent: agent.clone(),
                    // A line is sent with its Enter; the Enter key alone
                    // sends an empty one.
                    enter: text.is_some(),
                    text,
                    key,
                },
            );
            let page = format!(
                "{here}/login{}",
                agent
                    .as_deref()
                    .map_or(String::new(), |a| format!("?agent={}", url_encode(a)))
            );
            back(&page, r.map(|_| t("sent").into()))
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
                        account: opt(form, "account"),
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
        "agent-rename" => {
            let a = f(form, "agent").trim().to_string();
            back(
                &format!("{here}#agents"),
                get::<String>(
                    c,
                    Op::AgentRename {
                        name: name.into(),
                        agent: a.clone(),
                        to: f(form, "to").trim().to_string(),
                        code: f(form, "code").into(),
                    },
                )
                .map(|new| trt!("{agent} is {name} now", agent = a, name = new)),
            )
        }
        "mail" => {
            let on = f(form, "on") == "on";
            back(
                &format!("{here}#mail"),
                get::<bool>(
                    c,
                    Op::SpaceMail {
                        name: name.into(),
                        on,
                        code: f(form, "code").into(),
                    },
                )
                .map(|_| {
                    if on {
                        t("The agents have mailboxes")
                    } else {
                        t("The agents have no mailboxes now")
                    }
                    .to_string()
                }),
            )
        }
        "share-chats" => {
            let on = f(form, "on") == "on";
            back(
                &format!("{here}#shared-chats"),
                get::<bool>(
                    c,
                    Op::SpaceShareChats {
                        name: name.into(),
                        on,
                        code: f(form, "code").into(),
                    },
                )
                .map(|_| {
                    if on {
                        t("The agents may read each other's chats")
                    } else {
                        t("The agents no longer read each other's chats")
                    }
                    .to_string()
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
                    agent: opt(form, "agent").filter(|_| action == "chat-new"),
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
                        let to = format!("{here}/claude/chat/{}", url_encode(&o.id));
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
                        &format!("{here}/claude/chat/{}", url_encode(&o.id)),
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
