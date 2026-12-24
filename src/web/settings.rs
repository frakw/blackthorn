//! The Settings page: updates, language, secrets, the CA, the agents' programs, Tailscale, notifications.

use super::*;

/// Which settings are lists of addresses, and of what kind.
pub(super) fn list_kind(key: &str) -> Option<&'static str> {
    match key {
        "inbound.admin_from" | "never_manage" | "inbound.deny_from" | "ssh_from" => Some("ip"),
        "web.listen" => Some("socket"),
        _ => None,
    }
}

pub(super) fn update_card(c: &Ctx) -> String {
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
pub(super) fn language_card(c: &Ctx, settings: bool) -> String {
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

pub(super) fn settings_page(c: &Ctx, flash: &Flash) -> Reply {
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
    let codex = get::<ops::ProgramView>(c, Op::CodexShow).unwrap_or_default();
    let claude = get::<ops::ProgramView>(c, Op::ClaudeShow).unwrap_or_default();
    let agy = get::<ops::ProgramView>(c, Op::AntigravityShow).unwrap_or_default();
    // The agents built in since v0.39, each with its installer.
    let more: Vec<(&str, ops::ProgramView)> = [crate::agents::OPENCODE, crate::agents::GROK]
        .into_iter()
        .filter_map(|a| {
            get::<ops::ProgramView>(c, Op::ProgramShow { agent: a.into() })
                .ok()
                .map(|v| (a, v))
        })
        .collect();
    let more_cards: String = more.iter().map(|(a, v)| program_card(c, a, v)).collect();
    let ca = ca_card(c);
    let secrets = all_secrets_card(c);
    let b = format!(
        "<h1>{}</h1>{}{}{}{}{}{more_cards}{}{}{ca}{secrets}<section class=\"card\"><h2>{}</h2><p class=\"hint\">{}{you} {}</p>\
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
    let watched = if claude.running {
        "claude"
    } else if codex.running {
        "codex"
    } else if agy.running {
        "antigravity"
    } else if let Some((a, _)) = more.iter().find(|(_, v)| v.running) {
        a
    } else if ts.busy.is_some() {
        "tailscale"
    } else {
        ""
    };
    let head = if watched.is_empty() {
        String::new()
    } else {
        format!("<meta http-equiv=\"refresh\" content=\"5;url=/settings#{watched}\">")
    };
    Reply::Html(200, page_with(c, t("Settings"), &b, flash, &head))
}

/// Every secret on the hub: what to replace, and where, after a break-in.
pub(super) fn all_secrets_card(c: &Ctx) -> String {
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
pub(super) fn ca_card(c: &Ctx) -> String {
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
pub(super) fn install_state(
    c: &Ctx,
    v: &ops::ProgramView,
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
pub(super) fn claude_card(c: &Ctx, v: &ops::ProgramView) -> String {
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
pub(super) fn antigravity_card(c: &Ctx, v: &ops::ProgramView) -> String {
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
pub(super) fn codex_card(c: &Ctx, v: &ops::ProgramView) -> String {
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

/// OpenCode or Grok Build on the hub: installed, which version; install
/// or update.
pub(super) fn program_card(c: &Ctx, agent: &str, v: &ops::ProgramView) -> String {
    let Some(spec) = crate::agents::built_in(agent) else {
        return String::new();
    };
    let Some(which) = spec.install else {
        return String::new();
    };
    let state = install_state(
        c,
        v,
        &spec.product,
        &format!("/program/{}/install", url_encode(agent)),
        ops::program_unit(which),
        &tr!("Spaces can run {agent} once it is.", agent = spec.title),
    );
    let about = match which {
        crate::agents::Installer::OpenCode => t(
            "The open source coding agent, which works with many model providers. The hub installs the version \
             the Agent Client Protocol's registry lists, from OpenCode's own releases and checked against the \
             registry's SHA-256, into <code>/opt/opencode</code>, where spaces can run it but not change it. Each \
             OpenCode space signs in to its providers on its own, from its page.",
        ),
        _ => t(
            "xAI's coding agent. It is installed with xAI's own installer, where spaces can run it but not \
             change it; spaces use a new version once restarted. Each Grok space signs in on its own, with an \
             xAI account (a device code) or an xAI API key.",
        ),
    };
    format!(
        "<section class=\"card\" id=\"{}\"><h2>{}</h2><p class=\"hint\">{about}</p>{state}</section>",
        esc(agent),
        esc(&spec.product),
    )
}

pub(super) fn tailscale_card(c: &Ctx, v: &ops::TailscaleView) -> String {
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

pub(super) fn notify_card(c: &Ctx) -> String {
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

pub(super) fn updating_page(c: &Ctx, tag: &str) -> Reply {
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

pub(super) fn settings_post(c: &Ctx, form: &HashMap<String, String>) -> Reply {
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
