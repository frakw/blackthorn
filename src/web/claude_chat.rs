//! A Claude chat's page: reading along, typing, answering, moving and exporting; and the Approvals page.

use super::*;

/// A chat's id as it may appear in a path.
pub(super) fn chat_id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// A message to Claude: its text, and the pictures it mentions (added on
/// the chat page, as @.uploads/…) shown instead of named.
pub(super) fn claude_said_html(n: &str, text: &str) -> String {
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
pub(super) fn queued_html(title: &str, messages: &str, held: &str) -> String {
    format!("<div class=\"queued\"><p class=\"item-meta\">{title}</p>{messages}{held}</div>")
}

/// The items of a chat, as HTML.
pub(super) fn chat_items_html(n: &str, items: &[crate::chat::Item]) -> String {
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
pub(super) fn model_label(id: &str) -> String {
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
pub(super) fn model_button(model: &str, setting: &str, effort: &str) -> String {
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
pub(super) fn chat_state_html(c: &Ctx, n: &str, id: &str, feed: &crate::chat::Feed) -> String {
    // Pressing keys needs this browser unlocked, and leave to use the space.
    let may = c.chat && may_use(feed);
    let key = |k: &str, label: &str, class: &str| {
        format!(
            "<form method=\"post\" action=\"/space/{n}/claude/chat/{id}/key\" class=\"inline chat-key\">{}\
             <input type=\"hidden\" name=\"key\" value=\"{}\"><button class=\"{class}\">{}</button></form>",
            csrf(c),
            esc(k),
            esc(label)
        )
    };
    let sc = &feed.screen;
    let back_to = format!("/space/{n}/claude/chat/{id}");
    let asks: String = feed.asks.iter().map(|a| ask_card(c, a, &back_to)).collect();
    let signed_out = if feed.signed_out {
        format!(
            "<div class=\"chat-state asking\">{} <a class=\"btn\" href=\"/space/{n}#login\">{}</a></div>",
            t("This space is signed out of Claude: nothing sent here gets an answer."),
            t("Sign in")
        )
    } else {
        String::new()
    };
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
    format!("{asks}{signed_out}{state}{queued}")
}

/// One root command asked for: what, where, why to look twice, and (while
/// it waits, for an unlocked browser) approve and refuse.
pub(super) fn ask_card(c: &Ctx, a: &crate::asks::Ask, back_to: &str) -> String {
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

pub(super) fn not_found(c: &Ctx, flash: &Flash) -> Reply {
    nothing_here(c, t("Not found"), t("Not found"), "/", t("Map"), flash)
}

/// A page for what is not there (a wrong address, a space or a machine
/// that is gone), with the way to where such things are listed.
pub(super) fn nothing_here(
    c: &Ctx,
    title: &str,
    what: &str,
    list: &str,
    list_name: &str,
    flash: &Flash,
) -> Reply {
    Reply::Html(
        404,
        page(
            c,
            title,
            &format!(
                "<h1>{}</h1><p><a class=\"btn\" href=\"{list}\">{}</a></p>",
                esc(what),
                esc(list_name)
            ),
            flash,
        ),
    )
}

pub(super) fn approvals_page(c: &Ctx, flash: &Flash) -> Reply {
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
pub(super) fn may_use(feed: &crate::chat::Feed) -> bool {
    feed.level.map_or(true, |l| l >= crate::state::Level::Use)
}

pub(super) fn chat_page(c: &Ctx, name: &str, id: &str, flash: &Flash) -> Reply {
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
            "<form method=\"post\" action=\"/space/{n}/claude/chat/{id}/unlock\" class=\"card stack chat-unlock\">{}\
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
            "<form method=\"post\" action=\"/space/{n}/claude/chat/{id}/send\" id=\"composer\" class=\"composer\">{}\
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
        "<div class=\"chat-page\" data-feed=\"/space/{n}/claude/chat/{id}/feed\" data-offset=\"{}\" data-csrf=\"{}\">\
         <div class=\"page-head\"><div><p class=\"crumbs\"><a href=\"/space/{n}#chats\">← {}</a></p>\
         <h1 class=\"chat-h\">{}</h1></div><div class=\"buttons\">{}<code class=\"hint\">{}</code></div></div>\
         <div class=\"chat-log\" id=\"chat-log\" aria-live=\"polite\" translate=\"no\">{}{}</div>\
         <div id=\"chat-state\">{}</div>{composer}</div>",
        feed.offset,
        esc(&c.csrf),
        esc(name),
        esc(if feed.title.is_empty() { t("Chat") } else { feed.title.as_str() }),
        (if feed.level >= Some(crate::state::Level::Manage) {
            move_pop(c, name, &format!("/space/{n}/claude/chat/{id}"), true)
        } else {
            String::new()
        }) + &export_pop(&format!("/space/{n}/claude/chat/{id}")),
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
pub(super) fn chat_moved(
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
pub(super) fn move_pop(c: &Ctx, name: &str, here: &str, claude_chat: bool) -> String {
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
pub(super) fn export_pop(here: &str) -> String {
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

pub(super) fn chat_export(
    c: &Ctx,
    name: &str,
    id: &str,
    agent: Option<&str>,
    query: &HashMap<String, String>,
) -> Reply {
    let ok = if agent.is_some() {
        crate::bridge::id_ok(id)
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

pub(super) fn chat_feed(c: &Ctx, name: &str, id: &str, query: &HashMap<String, String>) -> Reply {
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

pub(super) fn chat_post(
    c: &Ctx,
    name: &str,
    id: &str,
    action: &str,
    form: &HashMap<String, String>,
) -> Reply {
    if !chat_id_ok(id) {
        return Reply::Json(404, "{\"error\":\"no such chat\"}".into());
    }
    let here = format!("/space/{}/claude/chat/{id}", url_encode(name));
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
