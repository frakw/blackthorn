//! The Spaces page and a space's own: its agents, machines, secrets, sharing and what it did.

use super::*;

/// Where the space is reached from: the Claude app (Claude's Remote
/// Control), the Codex app (Codex's), the hub's chats, or only a terminal.
pub(super) fn reach_badge(s: &SpaceView) -> String {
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
pub(super) fn level_text(l: crate::state::Level) -> &'static str {
    use crate::state::Level;
    match l {
        Level::View => t("you may view"),
        Level::Use => t("you may use"),
        Level::Manage => t("you may manage"),
        Level::Owner => t("owner"),
    }
}

/// A size in KB as people read it: "7 KB", "1.7 MB", "474 MB", "1.2 GB".
pub(super) fn size_word(kb: u64) -> String {
    match kb {
        0..=1023 => format!("{kb} KB"),
        1024..=10_239 => format!("{:.1} MB", kb as f64 / 1024.0),
        10_240..=1_048_575 => format!("{} MB", kb / 1024),
        _ => format!("{:.1} GB", kb as f64 / 1_048_576.0),
    }
}

/// A space's or agent's state ("running", "needs login"…) in the page's
/// language; one it does not know stays as it is.
pub(super) fn state_word(s: &str) -> String {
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
pub(super) fn agents_meta(s: &SpaceView) -> String {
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

pub(super) fn space_controls(c: &Ctx, s: &SpaceView) -> String {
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
pub(super) fn machine_badge(m: &MachineView) -> String {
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
pub(super) fn parse_usual(v: &str) -> crate::state::Access {
    if v == "user" {
        crate::state::Access::User
    } else {
        crate::state::Access::Readonly
    }
}

/// The root time a form asks for: a preset, a number of hours, forever.
pub(super) fn root_value(form: &HashMap<String, String>) -> String {
    match f(form, "root_for") {
        "custom" => format!("{}h", f(form, "root_hours").trim()),
        v => v.to_string(),
    }
}

/// For how long root is given: presets, a number of hours, or forever.
pub(super) fn root_select(default: &str, ask: bool) -> String {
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
pub(super) fn link_icon(s: &MachineView) -> String {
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
pub(super) fn machines_line(s: &SpaceView) -> String {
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

pub(super) fn space_card(c: &Ctx, s: &SpaceView) -> String {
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

/// A space's mailboxes: each agent's letters, and the switch.
fn mail_card(c: &Ctx, s: &SpaceView, can_manage: bool) -> String {
    if s.agents.len() < 2 && !s.mail {
        return String::new();
    }
    let n = url_encode(&s.name);
    let mut b =
        format!(
            "<section class=\"card\" id=\"mail\"><h2>{}</h2><p>{}</p>",
            t("Mailboxes"),
            if s.mail {
                t("This space's agents can leave each other letters: one writes a letter, the hub \
               delivers it within about a minute, and the other reads it when it next looks. \
               Nothing wakes an agent for a letter. Every letter is shown here.")
            } else {
                t(
                    "Turned on, this space's agents can leave each other letters, which the hub \
               delivers; an agent reads its letters when it next looks, and nothing wakes it for \
               one. Every letter is shown here. A letter may ask another agent to do something \
               with what that agent is allowed.",
                )
            }
        );
    if s.mail {
        let letters = get::<Vec<ops::Letter>>(
            c,
            Op::MailList {
                name: s.name.clone(),
            },
        )
        .unwrap_or_default();
        for a in &s.agents {
            let mine: Vec<&ops::Letter> = letters.iter().filter(|l| l.to == a.agent).collect();
            b.push_str(&format!(
                "<h3>{} <span class=\"badge\">{}</span></h3>",
                esc(&a.agent),
                mine.len()
            ));
            if mine.is_empty() {
                b.push_str(&format!("<p class=\"hint\">{}</p>", t("No letters.")));
                continue;
            }
            b.push_str("<ul class=\"mail\">");
            for l in mine {
                b.push_str(&format!(
                    "<li><details><summary><b>{}</b> <span class=\"hint\">{} · {}</span></summary>\
                     <pre class=\"wrap\">{}</pre></details></li>",
                    if l.subject.is_empty() {
                        esc(t("(no subject)"))
                    } else {
                        esc(&l.subject)
                    },
                    trt!("from {agent}", agent = l.from),
                    when_utc(l.date),
                    esc(&l.body)
                ));
            }
            b.push_str("</ul>");
        }
    }
    if can_manage {
        b.push_str(&format!(
            "<form method=\"post\" action=\"/space/{n}/mail\" class=\"form\">{}\
             <input type=\"hidden\" name=\"on\" value=\"{}\"><div class=\"fields\">{}</div>\
             <div><button>{}</button></div></form>",
            csrf(c),
            if s.mail { "off" } else { "on" },
            code_field(),
            if s.mail {
                t("Turn mailboxes off (the letters are deleted)")
            } else {
                t("Give the agents mailboxes")
            }
        ));
    }
    b.push_str("</section>");
    b
}

/// Whether a space's agents may read each other's chats, where it has
/// several.
fn share_chats_card(c: &Ctx, s: &SpaceView) -> String {
    if s.agents.len() < 2 && !s.share_chats {
        return String::new();
    }
    let (text, on, label) = if s.share_chats {
        (
            t("This space's agents may read each other's chats: the hub keeps each a read-only copy \
               of the others' (what was said, and the commands run), refreshed about every minute, \
               with the space's secrets masked. They cannot write to each other."),
            "off",
            t("Stop sharing chats"),
        )
    } else {
        (
            t("Each agent sees only its own chats. Turned on, the hub keeps each agent a read-only \
               copy of the others' chats (what was said, and the commands run), with the space's \
               secrets masked: what one agent was told, the others may then read."),
            "on",
            t("Let the agents read each other's chats"),
        )
    };
    format!(
        "<section class=\"card\" id=\"shared-chats\"><h2>{}</h2><p>{text}</p>\
         <form method=\"post\" action=\"/space/{}/share-chats\" class=\"form\">{}\
         <input type=\"hidden\" name=\"on\" value=\"{on}\"><div class=\"fields\">{}</div>\
         <div><button>{label}</button></div></form></section>",
        t("Chats between agents"),
        url_encode(&s.name),
        csrf(c),
        code_field(),
    )
}

/// A space's agents: how each stands, start or stop each, take one
/// away, add another.
pub(super) fn agents_card(c: &Ctx, s: &SpaceView, available: &[String]) -> String {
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
                // It cannot start: only be removed.
                "unsupported" => String::new(),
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
            let rename = pop_dialog(
                c,
                &format!("/space/{n}/agent-rename"),
                t("Rename"),
                "",
                &trt!("Rename {agent}", agent = a.agent),
                &format!(
                    "{hidden}<label>{} <input name=\"to\" maxlength=\"20\" \
                     pattern=\"[A-Za-z0-9][A-Za-z0-9_\\-]*\" autocomplete=\"off\" value=\"{}\" \
                     placeholder=\"{}\"></label><p class=\"hint\">{}</p>{}",
                    t("Name"),
                    esc(crate::agents::account(&a.agent).unwrap_or("")),
                    t("optional: work, personal"),
                    tr!(
                        "It shows after the kind: <code>{kind}.work</code>. Letters, digits, - and _; \
                         empty for the kind alone. Its sign-in and chats stay; the addresses of its \
                         chats change with its name.",
                        kind = a.kind()
                    ),
                    code_field()
                ),
                t("Rename"),
            );
            format!(
                "<li><span class=\"dot {}\"></span><b>{}</b> <span class=\"hint\">{}{}{}</span>\
                 <div class=\"buttons\">{control}{rename}{remove}</div></li>",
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
    // Another of a kind too, signed in to another account: for the agents
    // whose chats are on the hub.
    let more: Vec<&String> = available
        .iter()
        .filter(|a| {
            !s.has(a)
                || crate::config::CLAUDE == a.as_str()
                || s.of_kind(a).any(|x| s.is_bridged(&x.agent))
        })
        .collect();
    let add = if more.is_empty() {
        String::new()
    } else {
        format!(
            "<form method=\"post\" action=\"/space/{n}/agent-add\" class=\"stack\">{}\
             <div class=\"fields\"><label>{} <select name=\"add\">{}</select></label>\
             <label>{} <input name=\"account\" maxlength=\"20\" pattern=\"[A-Za-z0-9][A-Za-z0-9_\\-]*\" \
             autocomplete=\"off\" placeholder=\"{}\"></label>{}</div>\
             <p class=\"hint\">{}</p>\
             <p class=\"hint\">{}</p><div><button>{}</button></div></form>",
            csrf(c),
            t("Add"),
            more.iter()
                .map(|a| format!(
                    "<option value=\"{}\">{}</option>",
                    esc(a),
                    esc(&crate::config::agent_title(a))
                ))
                .collect::<String>(),
            t("Name"),
            t("optional: work, personal"),
            code_field(),
            t("A space can have several of one kind, each signed in to an account of its own: add the \
               kind again and name this one (it shows as <code>claude.work</code>). A new chat says \
               which one it is with. Each account's own terms apply."),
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
pub(super) fn host_option(h: &HostView, selected: bool) -> String {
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
pub(super) fn offers(h: &HostView, want: &str) -> bool {
    match want {
        "ask" => h.ask,
        t => h.tiers.iter().any(|x| x.to_string() == t),
    }
}

/// The rules of a space's name, for the form (state::validate_name).
pub(super) const NAME_PATTERN: &str = "[a-z][a-z0-9\\-]{0,31}";
pub(super) const NAME_RULES: &str =
    nt("1–32 characters: lowercase letters, digits and '-', starting with a letter");

pub(super) fn new_space_form(c: &Ctx, o: &Overview) -> String {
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
    let agents_hint =
        format!(
        "{}{}",
        t("Each runs as a user of its own on this hub (none reads another's sign-in or chats) \
           and works on the machines as the space does. More can be added later."),
        // Those blackthorn installs and has not yet are not listed:
        // say where they come from.
        if crate::agents::BUILT_IN
            .iter()
            .all(|a| o.agents.iter().any(|b| b == a))
        {
            String::new()
        } else {
            format!(
                " {}",
                t("Agents not listed here (Codex, Antigravity, OpenCode, Grok) are installed on \
                   <a href=\"/settings\">Settings</a> first.")
            )
        }
    );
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

pub(super) fn spaces_page(c: &Ctx, flash: &Flash) -> Reply {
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

/// A sign-in in a terminal the hub shows: what the agent's own sign-in
/// command prints, a line to answer it with, and the keys its menus take.
/// The page reads the terminal again every few seconds, and finishes by
/// itself once the command has ended well.
pub(super) fn sign_in_page(
    c: &Ctx,
    name: &str,
    query: &HashMap<String, String>,
    flash: &Flash,
) -> Reply {
    let agent = query.get("agent").cloned().filter(|a| !a.is_empty());
    let n = url_encode(name);
    let shown = match get::<ops::LoginShown>(
        c,
        Op::LoginScreen {
            name: name.into(),
            agent: agent.clone(),
        },
    ) {
        Ok(s) => s,
        Err(e) => return back(&format!("/space/{n}"), Err(e)),
    };
    let (q, hidden) = match &agent {
        Some(a) => (
            format!("?agent={}", url_encode(a)),
            format!(
                "<input type=\"hidden\" name=\"agent\" value=\"{}\">",
                esc(a)
            ),
        ),
        None => Default::default(),
    };
    let keys: String = SPECIAL_KEYS
        .iter()
        .map(|k| {
            format!(
                "<form method=\"post\" action=\"/space/{n}/login-send\" class=\"inline send\">{}{hidden}\
                 <input type=\"hidden\" name=\"key\" value=\"{k}\"><button>{k}</button></form>",
                csrf(c)
            )
        })
        .collect();
    // The link it shows, if it shows one yet (the page finds it as the
    // terminal changes).
    let link = match &shown.url {
        Some(url) => format!(
            "<p class=\"login-link\"><a class=\"btn\" href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">{}</a> {}</p>",
            esc(url),
            t("Open the link it shows"),
            login_host_note(url)
        ),
        None => format!(
            "<p class=\"login-link\" hidden><a class=\"btn\" target=\"_blank\" rel=\"noopener noreferrer\">{}</a> <code></code></p>",
            t("Open the link it shows")
        ),
    };
    let body = format!(
        "<section class=\"card\"><h1>{}</h1><p class=\"hint\">{}</p>\
         <pre class=\"screen\" data-src=\"/space/{n}/login/screen{q}\" data-until=\"{}\" data-then=\"login-done\" \
         data-link=\".login-link\">{}</pre>{link}\
         <form method=\"post\" action=\"/space/{n}/login-send\" class=\"send typing\">{}{hidden}<input name=\"text\" \
         placeholder=\"{}\" autocomplete=\"off\" autocapitalize=\"off\" spellcheck=\"false\"><button>{}</button></form>\
         <div class=\"buttons keys\">{keys}</div>\
         <div class=\"buttons\"><form method=\"post\" action=\"/space/{n}/login-finish\" id=\"login-done\" class=\"inline\">{}{hidden}\
         <button class=\"primary\">{}</button></form>{}</div></section>",
        tr!("Sign in {space}", space = name),
        t("This is the agent's own sign-in, in a terminal on the hub. Answer what it asks: type a line, or \
           press its keys. When it has signed in, the space starts by itself."),
        esc(ops::SIGNED_IN_LINE),
        esc(&shown.screen),
        csrf(c),
        t("type a line, Enter sends it"),
        t("Send"),
        csrf(c),
        t("It has signed in: finish"),
        button(c, &format!("/space/{n}/login-cancel"), t("Cancel"), "link", &hidden),
    );
    Reply::Html(200, page(c, t("Sign in"), &body, flash))
}

/// A space's page; `archived`: its archived chats are listed too.
pub(super) fn space_page(c: &Ctx, name: &str, archived: bool, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, name, flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(s) = o.spaces.iter().find(|s| s.name == name) else {
        return nothing_here(c, name, t("No such space"), "/spaces", t("Spaces"), flash);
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
        let which = which(s, &a.agent);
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
                "<section class=\"card attention\" id=\"login\"><h2>{}{which}</h2><p>{}</p><h3>{}</h3><p class=\"hint\">{}</p>\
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
                "<section class=\"card attention\" id=\"login\"><h2>{}{which}</h2><p>{}</p><h3>{}</h3><p class=\"hint\">{}</p>\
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
        } else if a.sign_in == SignIn::Shown {
            let title = crate::config::agent_title(&a.agent);
            let key = if a.takes_key {
                format!(
                    "<h3>{}</h3><p class=\"hint\">{}</p><form method=\"post\" action=\"/space/{n}/login-key\" \
                     class=\"stack\">{}{}<label>{} <input name=\"key\" type=\"password\" required autocomplete=\"off\" \
                     spellcheck=\"false\"></label><div><button>{}</button></div></form>",
                    t("With an API key"),
                    t("Billed to the key's account. Give the space a key of its own, so it can be revoked alone."),
                    csrf(c),
                    hidden,
                    t("API key"),
                    t("Sign in with the key"),
                )
            } else {
                String::new()
            };
            b.push_str(&format!(
                "<section class=\"card attention\" id=\"login\"><h2>{}{which}</h2><p>{}</p>{}{key}</section>",
                tr!("Sign in to {agent}", agent = title),
                tr!(
                    "{agent} asks to be signed in. Start, and answer its own sign-in on the page that opens.",
                    agent = title
                ),
                button(c, &format!("/space/{n}/login"), t("Start sign-in"), "primary", &hidden),
            ));
        } else if a.kind() == crate::config::CLAUDE {
            b.push_str(&format!(
                "<section class=\"card attention\" id=\"login\"><h2>{}{which}</h2><p>{}</p>{}</section>",
                t("Sign in to Claude"),
                t("Claude signs in once. Start, open the link on any device, then paste the code it shows."),
                button(c, &format!("/space/{n}/login"), t("Start sign-in"), "primary", &hidden)
            ));
        }
    }

    // A Claude that lost its sign-in keeps its file, and starts over and
    // over: its terminal is what says so.
    for a in s
        .of_kind(crate::config::CLAUDE)
        .filter(|a| can_manage && a.state == "running")
    {
        if !get::<String>(
            c,
            Op::SpaceScreen {
                name: s.name.clone(),
                agent: Some(a.agent.clone()),
            },
        )
        .is_ok_and(|screen| ops::says_signed_out(&screen))
        {
            continue;
        }
        let which = which(s, &a.agent);
        b.push_str(&format!(
            "<section class=\"card attention\" id=\"login\"><h2>{}{which}</h2><p>{}</p>{}</section>",
            t("Claude was signed out"),
            t("Its terminal says it is not signed in, so it cannot start. Sign it in again: open the link on any \
               device, then paste the code it shows."),
            button(
                c,
                &format!("/space/{n}/login"),
                t("Start sign-in"),
                "primary",
                &format!("<input type=\"hidden\" name=\"agent\" value=\"{}\">", esc(&a.agent)),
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
        b.push_str(&bridged_chats_card(c, s, a, archived));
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
        } else if a.kind() != crate::config::CLAUDE {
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
            // One that signs in with a command of its own may have
            // more than one account to sign in to (OpenCode's providers).
            if can_manage
                && a.state != "needs login"
                && (a.kind() == crate::config::CLAUDE
                    || a.sign_in == SignIn::Shown
                    || a.state != "running")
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
        // Its maker's app reaches the space's first of the kind.
        let first = s.agent(a.kind()).is_some_and(|f| f.agent == a.agent);
        b.push_str(&if a.remote == Some(Remote::Antigravity) && first {
            antigravity_space_card(c, s, a)
        } else {
            auto_allow_card(c, s, a)
        });
    }
    b.push_str(&agents_card(c, s, &o.agents));
    b.push_str(&share_chats_card(c, s));
    b.push_str(&mail_card(c, s, can_manage));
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
pub(super) fn sharing_card(c: &Ctx, s: &SpaceView, lvl: crate::state::Level) -> String {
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
pub(super) fn import_card(c: &Ctx, s: &SpaceView) -> String {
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

/// Whether the space's Claude is signed out: its open chats still run,
/// and answer nothing.
pub(super) fn claude_signed_out(s: &SpaceView, agent: &str) -> bool {
    let agent = if agent.is_empty() {
        crate::config::CLAUDE
    } else {
        agent
    };
    s.agent(agent).is_some_and(|a| a.state == "needs login")
}

/// Which of a space's agents of a kind one is, where it has several or
/// this one has a name of its own: a badge with its name ("claude.work").
pub(super) fn which(s: &SpaceView, agent: &str) -> String {
    let kind = crate::agents::kind(agent);
    if kind == agent && s.of_kind(kind).count() < 2 {
        return String::new();
    }
    format!(" <span class=\"badge\">{}</span>", esc(agent))
}

pub(super) fn chats_card(c: &Ctx, s: &SpaceView) -> String {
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
    let claudes: Vec<&crate::ops::AgentView> = s.of_kind(crate::config::CLAUDE).collect();
    // A new chat is with one of them: which, where the space has several.
    let with = if claudes.len() > 1 {
        format!(
            "<label>{} <select name=\"agent\">{}</select></label>",
            t("With"),
            claudes
                .iter()
                .map(|a| format!(
                    "<option value=\"{}\">{}{}</option>",
                    esc(&a.agent),
                    esc(&crate::config::agent_title(&a.agent)),
                    if a.state == "running" {
                        String::new()
                    } else {
                        format!(" ({})", esc(&state_word(&a.state)))
                    }
                ))
                .collect::<String>()
        )
    } else {
        String::new()
    };
    let now = crate::state::now();
    let lvl = s.level.unwrap_or(crate::state::Level::Owner);
    let can_use = lvl >= crate::state::Level::Use;
    let can_manage = lvl >= crate::state::Level::Manage;
    let mut rows = String::new();
    for ch in &chats {
        let id = esc(&ch.id);
        let hidden = format!("<input type=\"hidden\" name=\"id\" value=\"{id}\">");
        let running = ch.running || ch.main || ch.window;
        let signed_out = claude_signed_out(s, &ch.agent);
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
                if ch.waiting || signed_out { " warn" } else { "" },
                if signed_out {
                    t("needs login")
                } else if ch.waiting {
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
            "<li class=\"chat\"><div class=\"chat-main\"><a class=\"chat-title\" href=\"/space/{n}/{}/chat/{id}\">{}</a>\
             <span class=\"item-meta\">{}{} · {} · <code>{}</code></span></div>\
             <div class=\"chat-actions\">{side}</div></li>",
            url_encode(if ch.agent.is_empty() { crate::config::CLAUDE } else { &ch.agent }),
            esc(&ch.title),
            if claudes.len() > 1 {
                format!("{} · ", esc(&crate::config::agent_title(&ch.agent)))
            } else {
                String::new()
            },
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
            "<p class=\"hint\">{}</p>{with}{}<p class=\"hint\">{}</p>",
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

/// "read-only", "user" or "root" (a login, a usual access) in the page's
/// language.
pub(super) fn tier_word(s: &str) -> String {
    match s {
        "read-only" => t("read-only").to_string(),
        "user" => t("user").to_string(),
        other => other.to_string(),
    }
}

/// A space's secrets: names, where they are, set or replace one (never
/// shown again), remove one.
pub(super) fn secrets_card(c: &Ctx, s: &SpaceView, can_manage: bool) -> String {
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
pub(super) fn machines_card(c: &Ctx, s: &SpaceView, o: &Overview, can_manage: bool) -> String {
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
pub(super) fn when_utc(t: u64) -> String {
    let s = crate::ops::rfc3339(t);
    format!("{} UTC", s.get(..16).unwrap_or(&s).replace('T', " "))
}

pub(super) fn activity_card(c: &Ctx, s: &SpaceView) -> String {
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

pub(super) fn duration_select(options: &[&str], default: &str, forever: bool) -> String {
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
