//! The Chats page: every chat you may see, across spaces.

use super::*;

/// Every chat of the spaces the account may see: newest first, each with
/// its space and machine; and a new one, in a space you choose.
pub(super) fn chats_page(c: &Ctx, flash: &Flash) -> Reply {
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
                    format!(
                        "/space/{}/{}/chat/{}",
                        url_encode(&s.name),
                        url_encode(if ch.agent.is_empty() {
                            crate::config::CLAUDE
                        } else {
                            &ch.agent
                        }),
                        url_encode(&ch.id)
                    ),
                    if ch.title.is_empty() {
                        t("(no name yet)").to_string()
                    } else {
                        ch.title
                    },
                    ch.modified,
                    if ch.waiting || (ch.running && claude_signed_out(s, &ch.agent)) {
                        "warn"
                    } else if ch.running {
                        "ok"
                    } else {
                        "idle"
                    },
                    format!(
                        "{} · {}",
                        crate::config::agent_title(if ch.agent.is_empty() {
                            crate::config::CLAUDE
                        } else {
                            &ch.agent
                        }),
                        if ch.running && claude_signed_out(s, &ch.agent) {
                            t("needs login")
                        } else if ch.waiting {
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
        match get::<Vec<crate::bridge::Chat>>(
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
                        "/space/{}/{}/chat/{}",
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
    // One form for each kind of agent; a space with several of the kind
    // is listed once for each ("SPACE|AGENT").
    let usable = |kind: &str, list: &[(&SpaceView, &str)]| -> String {
        list.iter()
            .filter(|(s, _)| s.level.map_or(true, |l| l >= crate::state::Level::Use))
            .map(|(s, a)| {
                let place = tr!(
                    "{space} (on {machines})",
                    space = s.name,
                    machines = s.hosts_text()
                );
                if s.of_kind(kind).count() > 1 {
                    format!(
                        "<option value=\"{}|{}\">{} · {}</option>",
                        esc(&s.name),
                        esc(a),
                        place,
                        esc(&crate::config::agent_title(a))
                    )
                } else {
                    format!(
                        "<option value=\"{}|{}\">{}</option>",
                        esc(&s.name),
                        esc(a),
                        place
                    )
                }
            })
            .collect()
    };
    let claudes: Vec<(&SpaceView, &str)> = claude
        .iter()
        .flat_map(|s| {
            s.of_kind(crate::config::CLAUDE)
                .map(move |a| (*s, a.agent.as_str()))
        })
        .collect();
    let claude_opts = usable(crate::config::CLAUDE, &claudes);
    let mut kinds: Vec<&str> = bridged
        .iter()
        .map(|(_, a)| crate::agents::kind(a))
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    let kinds: Vec<(&str, String)> = kinds
        .into_iter()
        .map(|k| {
            let list: Vec<(&SpaceView, &str)> = bridged
                .iter()
                .filter(|(_, a)| crate::agents::kind(a) == k)
                .copied()
                .collect();
            (k, usable(k, &list))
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
