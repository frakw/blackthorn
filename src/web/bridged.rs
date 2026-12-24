//! Chats of the agents behind the hub's bridges (Codex, ACP): their cards on a space's page, a chat's page, its feed and its forms.

use super::*;

/// The unlock form for typing into chats from this browser, sent to `to`.
/// Where a sign-in link leads, beside its button. The link is read off
/// the space's own terminal, so one that leads elsewhere than a provider
/// the hub knows says so.
pub(super) fn login_host_note(url: &str) -> String {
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
    pub(super) static UNLOCK_SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The unlock form where a page first needs it; where it would need it
/// again (a space of several agents), a line that points to that one.
pub(super) fn unlock_once(c: &Ctx, to: &str, agent: &str) -> String {
    if UNLOCK_SHOWN.with(|u| u.replace(true)) {
        return format!(
            "<p class=\"hint\"><a href=\"#unlock\">{}</a></p>",
            t("Unlock this browser first (the form above) to type here.")
        );
    }
    unlock_form(c, to, agent)
}

pub(super) fn unlock_form(c: &Ctx, to: &str, agent: &str) -> String {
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
pub(super) fn chat_state_label(state: &str) -> &'static str {
    match state {
        "working" => t("working"),
        "waiting" => t("waiting for you"),
        "error" => t("error"),
        _ => "",
    }
}

/// The archived chats of a space's agent, each with a way back into the
/// list, under a box that shows or hides them.
pub(super) fn archived_chats(c: &Ctx, s: &SpaceView, agent: &str, shown: bool) -> String {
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
    let rows = match get::<Vec<crate::bridge::Chat>>(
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
                            &format!("/space/{n}/{a}/chat/{}/unarchive", url_encode(&ch.id)),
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
                        esc(crate::bridge::short_id(&ch.id)),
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

pub(super) fn bridged_chats_card(c: &Ctx, s: &SpaceView, agent: &str, archived: bool) -> String {
    let n = url_encode(&s.name);
    let lvl = s.level.unwrap_or(crate::state::Level::Owner);
    let can_use = lvl >= crate::state::Level::Use;
    let who = crate::config::agent_title(agent);
    let running = s.agent(agent).is_some_and(|a| a.state == "running");
    let list = if running {
        get::<Vec<crate::bridge::Chat>>(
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
                        "<li class=\"chat\"><div class=\"chat-main\"><a class=\"chat-title\" href=\"/space/{n}/{a}/chat/{id}\">{}</a>\
                         <span class=\"item-meta\">{} · <code>{}</code></span></div><div class=\"chat-actions\">{badge}</div></li>",
                        esc(if ch.title.is_empty() { t("(no message yet)") } else { ch.title.as_str() }),
                        ago(now.saturating_sub(ch.updated)),
                        esc(crate::bridge::short_id(&ch.id)),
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
        let models = get::<Vec<crate::bridge::Model>>(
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
                    bridged_model_picker(&models, "", "", false)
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
pub(super) fn auto_allow_form(c: &Ctx, s: &SpaceView, a: &crate::ops::AgentView) -> String {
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
pub(super) fn auto_allow_card(c: &Ctx, s: &SpaceView, a: &crate::ops::AgentView) -> String {
    format!(
        "<section class=\"card\" id=\"permissions\"><h2>{}</h2>{}</section>",
        t("Permission requests"),
        auto_allow_form(c, s, a)
    )
}

/// An Antigravity space's settings: its permission requests, and Remote
/// Control for the Antigravity app (on or off, and its name there).
pub(super) fn antigravity_space_card(c: &Ctx, s: &SpaceView, a: &crate::ops::AgentView) -> String {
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

pub(super) fn codex_remote_card(c: &Ctx, s: &SpaceView) -> String {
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
pub(super) fn bridged_items_html(n: &str, agent: &str, items: &[crate::bridge::Item]) -> String {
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
pub(super) fn bridged_state_html(c: &Ctx, n: &str, id: &str, feed: &crate::bridge::Feed) -> String {
    let may = c.chat && may_use_level(feed.level);
    let who = if feed.who.is_empty() {
        "Codex"
    } else {
        feed.who.as_str()
    };
    let here = format!("/space/{n}/{}/chat/{}", url_encode(&feed.agent), esc(id));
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

pub(super) fn may_use_level(l: Option<crate::state::Level>) -> bool {
    l.map_or(true, |l| l >= crate::state::Level::Use)
}

pub(super) fn bridged_page(
    c: &Ctx,
    name: &str,
    agent: &str,
    id: &str,
    query: &HashMap<String, String>,
    flash: &Flash,
) -> Reply {
    let n = url_encode(name);
    if !crate::bridge::id_ok(id) {
        return not_found(c, flash);
    }
    let turns: u32 = query
        .get("turns")
        .and_then(|t| t.parse().ok())
        .unwrap_or(30);
    let feed = match get::<crate::bridge::Feed>(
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
            format!("/space/{n}/{}/chat/{id}{q}", url_encode(&feed.agent)),
            None,
        );
    }
    let here = format!("/space/{n}/{agent}/chat/{}", esc(id));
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
        let models = get::<Vec<crate::bridge::Model>>(
            c,
            Op::CodexModels {
                name: name.into(),
                agent: Some(agent.into()),
            },
        )
        .unwrap_or_default();
        let picker = bridged_model_picker(&models, &feed.model, &feed.effort, true);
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
        esc(crate::bridge::short_id(id)),
    );
    let state = bridged_state_html(c, &n, id, &feed);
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
        bridged_items_html(&n, agent, &feed.items),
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

/// What the new view (web/chat.jsx) draws a chat's messages from: the items
/// as they are, their files by name, with a picture's address.
pub(super) fn bridged_items_json(
    n: &str,
    agent: &str,
    items: &[crate::bridge::Item],
) -> serde_json::Value {
    let files = |it: &crate::bridge::Item| -> Vec<serde_json::Value> {
        it.files
            .iter()
            .map(|f| {
                let name = crate::bridge::shown_name(f);
                match crate::bridge::picture_of(f) {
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

pub(super) fn bridged_feed(
    c: &Ctx,
    name: &str,
    agent: &str,
    id: &str,
    query: &HashMap<String, String>,
) -> Reply {
    if !crate::bridge::id_ok(id) {
        return Reply::Json(404, "{\"error\":\"no such chat\"}".into());
    }
    let since = query.get("since").and_then(|v| v.parse().ok()).unwrap_or(0);
    let turns = query
        .get("turns")
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    match get::<crate::bridge::Feed>(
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
                "state_html": bridged_state_html(c, &n, id, &f),
                "state": f.state,
                "title": f.title,
                "model": f.model,
                "effort": f.effort,
            });
            if query.get("view").is_some_and(|v| v == "new") {
                v["items"] = bridged_items_json(&n, &f.agent, &f.items);
                v["more"] = f.more.into();
            } else {
                v["html"] = bridged_items_html(&n, &f.agent, &f.items).into();
            }
            Reply::Json(200, v.to_string())
        }
        Err(e) => Reply::Json(400, serde_json::json!({ "error": e }).to_string()),
    }
}

pub(super) fn bridged_post(
    c: &Ctx,
    name: &str,
    agent: &str,
    id: &str,
    action: &str,
    form: &HashMap<String, String>,
) -> Reply {
    if !crate::bridge::id_ok(id) {
        return Reply::Json(404, "{\"error\":\"no such chat\"}".into());
    }
    let n = url_encode(name);
    let here = format!("/space/{n}/{agent}/chat/{id}");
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
                    with: bridged_with(form),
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
pub(super) fn unlock(c: &Ctx, form: &HashMap<String, String>, to: &str) -> Reply {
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
pub(super) fn bridged_model_picker(
    models: &[crate::bridge::Model],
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
pub(super) fn bridged_with(form: &HashMap<String, String>) -> crate::bridge::With {
    crate::bridge::With {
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
pub(super) fn bridged_new(c: &Ctx, name: &str, form: &HashMap<String, String>) -> Reply {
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
            with: bridged_with(form),
            title: f(form, "title").trim().into(),
        },
    ) {
        Ok(id) if crate::bridge::id_ok(&id) => {
            Reply::Redirect(format!("/space/{n}/{agent}/chat/{id}"), None)
        }
        Ok(_) => back(
            &format!("/space/{n}#{agent}-chats"),
            Err(t("the agent did not start a chat").into()),
        ),
        Err(e) => back(&format!("/space/{n}#{agent}-chats"), Err(e)),
    }
}
