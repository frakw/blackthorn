//! The first pages: what needs you, and the map.

use super::*;

pub(super) fn overview_or_error(
    c: &Ctx,
    title: &str,
    flash: &Flash,
) -> std::result::Result<Overview, Reply> {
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
pub(super) fn health(o: &Overview) -> String {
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
        .any(|s| s.agents.iter().any(|a| a.kind() == crate::config::CLAUDE));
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

pub(super) fn map_page(c: &Ctx, flash: &Flash) -> Reply {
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
        .chain(
            o.spaces
                .iter()
                .filter(|s| s.state != "unsupported")
                .flat_map(|s| s.agents.iter().map(move |a| (s, a)))
                .filter(|(_, a)| a.state == "unsupported")
                .map(|(s, a)| {
                    format!(
                        "<li><a href=\"/space/{}\">{}</a>: {} ({})</li>",
                        url_encode(&s.name),
                        esc(&s.name),
                        esc(&a.agent),
                        t("no longer supported")
                    )
                }),
        )
        .chain(o.hosts.iter().filter(|h| !h.blocked).filter_map(|h| {
            Some(format!(
                "<li><a href=\"/host/{}\">{}</a>: {}</li>",
                url_encode(&h.name),
                esc(&h.name),
                esc(h.trouble()?)
            ))
        }))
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
