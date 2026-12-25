//! The Machines page and a machine's own.

use super::*;

pub(super) fn hosts_page(c: &Ctx, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, t("Machines"), flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let mut b = format!("<h1>{}</h1>", t("Machines"));
    b.push_str(&format!(
        "<details class=\"card add\"{}><summary>{}</summary><p class=\"hint\">{}</p>\
         <form method=\"post\" action=\"/hosts/scan\" class=\"stack\">{}<div class=\"fields\"><label>{} <input name=\"name\" required \
         placeholder=\"fig\"></label><label>{} <input name=\"target\" required placeholder=\"user@100.72.0.3\"></label>\
         <label class=\"narrow\">{} <input name=\"port\" value=\"22\" inputmode=\"numeric\"></label></div>\
         <div><button class=\"primary\">{}</button></div></form></details>",
        if o.hosts.is_empty() { " open" } else { "" },
        t("+ Add a machine"),
        t("Linux or macOS with an SSH server, by IP address (its tailnet address works well). Next you check \
           that blackthorn reached the right machine."),
        csrf(c),
        t("Name"),
        t("Login"),
        t("Port"),
        t("Next: check it is the right machine"),
    ));
    if o.hosts.is_empty() {
        b.push_str(&format!("<p>{}</p>", t("No machines yet.")));
    } else {
        b.push_str("<div class=\"items\">");
        for h in &o.hosts {
            b.push_str(&host_card(h));
        }
        b.push_str("</div>");
    }
    Reply::Html(200, page(c, t("Machines"), &b, flash))
}

pub(super) fn host_card(h: &HostView) -> String {
    format!(
        "<article class=\"item\"><div class=\"item-head\"><span class=\"dot {}\"></span>\
         <a class=\"item-name\" href=\"/host/{}\">{}</a>{}</div>\
         <p class=\"item-meta\">{}@{}{} · {}</p><p class=\"item-meta\">{}</p><p class=\"{}\">{}</p>{}{}</article>",
        if h.blocked {
            "bad"
        } else if h.trouble().is_some() {
            "warn"
        } else {
            "ok"
        },
        url_encode(&h.name),
        esc(&h.name),
        match &h.readonly {
            Some(u) => format!(
                "<span class=\"badge ro\">{}</span>",
                tr!("read-only login: {user}", user = u)
            ),
            None => String::new(),
        } + &if h.open_from {
            format!(
                " <span class=\"badge warn\" title=\"{}\">{}</span>",
                t("Its key lines work from anywhere: the hub reaches it through NAT."),
                t("no address limit")
            )
        } else {
            String::new()
        },
        esc(&h.user),
        h.address,
        if h.port == 22 { String::new() } else { format!(":{}", h.port) },
        h.os,
        if h.spaces.is_empty() {
            t("spaces: none").to_string()
        } else {
            tr!("spaces: {names}", names = h.spaces.join(", "))
        },
        if h.blocked { "t-bad" } else { "item-meta" },
        esc(&h.status),
        h.trouble()
            .map(|p| format!("<p class=\"t-bad\">{}</p>", esc(p)))
            .unwrap_or_default(),
        h.clock
            .as_ref()
            .map(|p| format!("<p class=\"t-bad\">{}</p>", esc(&capital(p))))
            .unwrap_or_default(),
    )
}

/// The text with its first letter a capital.
pub(super) fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

pub(super) const FINGERPRINT_CMD: &str =
    "for f in /etc/ssh/ssh_host_*_key.pub; do ssh-keygen -lf \"$f\"; done";
/// The same on Windows (OpenSSH keeps its host keys in ProgramData).
pub(super) const FINGERPRINT_CMD_WIN: &str =
    "Get-ChildItem C:\\ProgramData\\ssh\\ssh_host_*_key.pub | ForEach-Object { ssh-keygen -lf $_.FullName }";

/// "Is this really <name>?": the host key fingerprints, how to compare them,
/// and the form that accepts them.
pub(super) fn keys_confirm(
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
                "<section class=\"card narrow\"><h1>{}</h1><p>{}</p>\
                 <ul class=\"fingerprints\">{fps}</ul>{}<p><a href=\"{}\">{}</a></p></section>",
                tr!("It is {name}", name = name),
                tr!(
                    "blackthorn reached <code>{addr}</code>, and the machine there shows the host keys recorded for \
                     {name} (every SSH server has its own, like an ID card): it is the same machine.",
                    html addr = addr,
                    name = name
                ),
                form(""),
                esc(cancel),
                t("Cancel"),
            );
        }
        // Another machine answers there, or this one was reinstalled.
        Some(false) => {
            return format!(
                "<section class=\"card narrow\"><h1>{}</h1>\
                 <p class=\"t-bad\">{}</p><ul class=\"fingerprints\">{fps}</ul>\
                 <p>{}</p>{}<p class=\"hint\">{}</p>{}{}</section>",
                tr!("That is not {name}", name = name),
                tr!(
                    "The machine at <code>{addr}</code> shows other host keys than the ones recorded for {name}: \
                     it is another machine (a typo, a wrong address, someone in between), unless {name} was \
                     reinstalled and has new keys.",
                    html addr = addr,
                    name = name
                ),
                tr!(
                    "<a href=\"{url}\">Stop here</a> unless you know {name} was reinstalled. Then, on {name} \
                     itself, run this and compare its lines with the ones above:",
                    url = cancel,
                    name = name
                ),
                copyable("fpcmd", FINGERPRINT_CMD),
                t("On Windows, in PowerShell as administrator:"),
                copyable("fpcmdwin", FINGERPRINT_CMD_WIN),
                form(&format!(
                    "<label class=\"check\"><input type=\"checkbox\" name=\"new_keys\" value=\"1\" required> {}</label>",
                    tr!("{name} was reinstalled, and these are its new keys", name = name)
                )),
            );
        }
        None => {}
    }
    format!(
        "<section class=\"card narrow\"><h1>{title}</h1>\
         <p>{reached}</p><ul class=\"fingerprints\">{fps}</ul>\
         <p>{differ}</p>\
         <ol class=\"steps\"><li>{run}{cmd}<p class=\"hint\">{win}</p>{wcmd}</li>\
         <li><form method=\"post\" action=\"{action}\" class=\"stack\">{csrf}{hidden}\
         <input type=\"hidden\" name=\"keys\" value=\"{keys}\">{code}<button class=\"primary\">{accept}</button></form></li></ol>\
         <p><a href=\"{cancel}\">{nomatch}</a></p></section>",
        title = tr!("Is this really {name}?", name = name),
        reached = tr!(
            "blackthorn reached <code>{addr}</code>. Every SSH server has its own <b>host keys</b>, like an ID \
             card, and these are the fingerprints of the ones it showed:",
            html addr = addr
        ),
        differ = tr!(
            "If something else answered at that address (a typo, another machine, someone in between), they \
             would differ. Once you accept them, blackthorn refuses to talk to {name} if they ever change.",
            name = name
        ),
        run = tr!(
            "On {name} itself, run this and compare its lines with the ones above (on Linux or macOS):",
            name = name
        ),
        win = t("On Windows, in PowerShell as administrator:"),
        nomatch = t("They do not match: stop here"),
        cmd = copyable("fpcmd", FINGERPRINT_CMD),
        wcmd = copyable("fpcmdwin", FINGERPRINT_CMD_WIN),
        action = esc(action),
        csrf = csrf(c),
        keys = esc(&serde_json::to_string(&scan.host_keys).unwrap_or_default()),
        code = code_field(),
        accept = tr!("They match: {action}", action = accept),
        cancel = esc(cancel),
    )
}

pub(super) fn host_scan(c: &Ctx, form: &HashMap<String, String>) -> Reply {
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
                &trt!("add {name}", name = name),
                "/hosts",
            );
            Reply::Html(200, page(c, t("Check the machine"), &b, &Flash::default()))
        }
        Err(e) => back("/hosts", Err(e)),
    }
}

pub(super) fn host_page(c: &Ctx, name: &str, flash: &Flash) -> Reply {
    let o = match overview_or_error(c, name, flash) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(h) = o.hosts.iter().find(|h| h.name == name) else {
        return nothing_here(
            c,
            name,
            t("No such machine"),
            "/hosts",
            t("Machines"),
            flash,
        );
    };
    let n = url_encode(&h.name);
    let line = get::<String>(c, Op::HostPubkey { name: name.into() }).unwrap_or_else(|e| e);
    let spaces: String = if h.spaces.is_empty() {
        t("none. <a href=\"/spaces\">Create one</a>").to_string()
    } else {
        h.spaces
            .iter()
            .map(|s| format!("<a href=\"/space/{}\">{}</a>", url_encode(s), esc(s)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut b = format!(
        "<div class=\"page-head\"><h1><span class=\"dot {}\"></span>{}</h1><div class=\"buttons\">{}</div></div>\
         <p class=\"item-meta\">{}</p><p class=\"{}\">{}</p>",
        if h.blocked { "bad" } else { "ok" },
        esc(&h.name),
        rename_dialog(c, &format!("/host/{n}/rename"), t("Rename machine"), "new", &h.name, "", ""),
        tr!(
            "{login} port {port} · {os} · spaces: {spaces}",
            login = format!("{}@{}", h.user, h.address),
            port = h.port,
            os = h.os,
            html spaces = spaces
        ),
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
        "<details class=\"more\"{}><summary>{}</summary>\
         <p>{}</p><p>{}</p>{}<p class=\"hint\">{}</p><p>{}</p>{}<p class=\"hint\">{}</p>{}\
         <p class=\"hint\">{}</p></details>",
        if h.os == crate::state::Os::Linux { "" } else { " open" },
        t("On macOS or Windows"),
        t("<b>macOS</b>: turn on Remote Login (System Settings → General → Sharing), then add the line as above."),
        t("<b>Windows</b>: first install OpenSSH Server and start it, in PowerShell as administrator (the \
           install can take several minutes; the last part lets only your tailnet reach port 22):"),
        copyable(
            "keywinsshd",
            "Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0; Start-Service sshd; \
             Set-Service sshd -StartupType Automatic; New-NetFirewallRule -Name sshd-tailnet -DisplayName \
             'OpenSSH (tailnet)' -Direction Inbound -Protocol TCP -LocalPort 22 -RemoteAddress 100.64.0.0/10 \
             -Action Allow"
        ),
        t("Where that fails (no Windows Update), install the MSI from \
           <a href=\"https://github.com/PowerShell/Win32-OpenSSH/releases\" target=\"_blank\" \
           rel=\"noopener noreferrer\">Win32-OpenSSH's releases</a> instead."),
        tr!(
            "Then, if {user} is an administrator, its key goes in a file of its own (made when sshd first \
             starts): run this in PowerShell as administrator:",
            user = h.user
        ),
        copyable("keywinadmin", &win_admin),
        tr!("Otherwise, as {user}, in PowerShell:", user = h.user),
        copyable("keywinuser", &win_user),
        tr!(
            "On macOS and Windows its spaces log in as {user}, with all it may do: logins of each space's own \
             are for Linux machines. Check login tells blackthorn which it is (and on Windows, whether commands \
             run in cmd.exe or PowerShell).",
            user = h.user
        ),
    );
    b.push_str(&format!(
        "<section class=\"card\" id=\"key\"><h2>{}</h2><p>{}</p>{}\
         <p class=\"hint\">{}</p>{}{limit}{others}<div class=\"buttons\">{}{}{limit_button}</div></section>",
        t("Key"),
        tr!(
            "blackthorn logs in to {machine} with its own key. Put this line in \
             <code>~{user}/.ssh/authorized_keys</code> there:",
            machine = h.name,
            user = h.user
        ),
        copyable("keyline", &line),
        tr!(
            "Or run this on {machine} as {user}:",
            machine = h.name,
            user = h.user
        ),
        copyable("keycmd", &install),
        button(
            c,
            &format!("/host/{n}/check"),
            t("Check login"),
            "primary",
            ""
        ),
        button(
            c,
            &format!("/host/{n}/rescan"),
            t("Check its host keys again"),
            "",
            ""
        ),
        limit = if h.open_from {
            format!(
                "<p class=\"t-warn\">{}</p>",
                tr!(
                    "This line has no address limit: it works from anywhere. {machine} is on the internet \
                     and the hub reaches it through NAT, so it never sees the hub's own address. Allow SSH to \
                     it only from your own address at its firewall, or put it on your tailnet and move it to \
                     its tailnet address.",
                    machine = h.name
                )
            )
        } else {
            format!(
                "<p class=\"hint\">{}</p>",
                t("The line works only from the hub's own address (<code>from=</code>). A machine on the \
                   internet that the hub reaches through NAT sees another one: put it on your tailnet, or \
                   turn the limit off for it.")
            )
        },
        limit_button = if h.open_from {
            pop_dialog(
                c,
                &format!("/host/{n}/limit-on"),
                t("Limit to the hub's address…"),
                "",
                &trt!("Limit {machine}'s key lines to the hub's address", machine = h.name),
                &format!(
                    "<p class=\"hint\">{}</p>{}",
                    t("Only where the machine sees the hub's own address (on your LAN or tailnet), or \
                       <code>ssh_from</code> says which one it sees; else blackthorn can no longer log in. \
                       Replace the key line on it afterwards."),
                    code_field()
                ),
                t("Limit"),
            )
        } else {
            pop_dialog(
                c,
                &format!("/host/{n}/limit-off"),
                t("Remove the address limit…"),
                "",
                &trt!("Key lines for {machine} without an address limit", machine = h.name),
                &format!(
                    "<p class=\"hint\">{}</p>{}",
                    t("Its key lines then work from anywhere: a space's agent that copied its key out could \
                       log in from elsewhere, past the hub's blocks. Allow SSH to the machine only from your \
                       own address at its firewall, if you can (on DigitalOcean, a Cloud Firewall). Replace \
                       the key line on it afterwards."),
                    code_field()
                ),
                t("Remove the limit"),
            )
        },
    ));
    b.push_str(&logins_card(c, h));
    b.push_str("<section class=\"row\">");
    b.push_str(&format!(
        "<section class=\"card\"><h2>{}</h2><p>{}</p><form method=\"post\" action=\"/host/{n}/move-scan\" class=\"stack\">{}\
         <div class=\"fields\"><label>{} <input name=\"target\" value=\"{}\" required></label>\
         <label class=\"narrow\">{} <input name=\"port\" value=\"{}\" inputmode=\"numeric\"></label></div>\
         <div><button>{}</button></div></form></section>",
        t("Address"),
        tr!(
            "Moved {name} to another network, such as its tailnet address? Its spaces stay. blackthorn first \
             checks that the machine at the new address is {name}: it must show the host keys recorded for it.",
            name = h.name
        ),
        csrf(c),
        t("Login"),
        esc(&format!("{}@{}", h.user, h.address)),
        t("Port"),
        h.port,
        t("Next: check it is the right machine"),
    ));
    if h.blocked {
        b.push_str(&format!(
            "<section class=\"card attention\"><h2>{}</h2><p>{}</p>{}</section>",
            t("Blocked"),
            if h.status.contains(" for ") {
                tr!(
                    "No space can reach {machine} until you unblock it or the time runs out.",
                    machine = h.name
                )
            } else {
                tr!(
                    "No space can reach {machine} until you unblock it.",
                    machine = h.name
                )
            },
            button(
                c,
                &format!("/host/{n}/unblock"),
                t("Unblock now"),
                "primary",
                ""
            )
        ));
    } else {
        b.push_str(&format!(
            "<section class=\"card\"><h2>{block}</h2><p>{}</p><form method=\"post\" action=\"/host/{n}/block\" class=\"stack\">{}<div class=\"fields\">{}<label>{} \
             <input name=\"reason\" placeholder=\"{}\"></label></div><div><button class=\"danger\">{block}</button></div></form></section>",
            tr!(
                "Cut every space off from {machine} now, including open connections.",
                machine = h.name
            ),
            csrf(c),
            duration_select(&["15m", "1h", "4h", "1d"], "1h", true).replace("value=\"forever\"", "value=\"\""),
            t("Reason"),
            t("optional"),
            block = t("Block"),
        ));
    }
    b.push_str(&format!(
        "<section class=\"card danger\"><h2>{}</h2><p>{}</p>\
         <form method=\"post\" action=\"/host/{n}/rm\" class=\"stack\" data-confirm=\"{}\">{}{}\
         <button class=\"danger\">{}</button></form></section></section>",
        t("Remove"),
        tr!(
            "Forget {machine} and delete its key. Delete its spaces first.",
            machine = h.name
        ),
        tr!("Remove machine {machine}?", machine = h.name),
        csrf(c),
        code_field(),
        t("Remove machine"),
    ));
    Reply::Html(200, page(c, &h.name, &b, flash))
}

/// The logins of the machine's spaces, and setting the machine up for
/// logins of each space's own.
/// Certificates on a set-up machine: whether it takes them, and removing
/// blackthorn's key line once it does.
pub(super) fn ca_html(c: &Ctx, h: &HostView) -> String {
    if !h.ca {
        return format!(
            "<p class=\"hint\">{}</p>",
            match &h.ca_problem {
                Some(p) => tr!(
                    "SSH certificates: not here ({problem}). The spaces log in with keys of their own.",
                    problem = p
                ),
                None => t("SSH certificates: not here. The spaces log in with keys of their own.").to_string(),
            }
        );
    }
    let key = if h.key_dropped {
        t("Only certificates open it: blackthorn's key line is gone.").to_string()
    } else {
        format!(
            "{}<form method=\"post\" action=\"/host/{}/drop-key\" class=\"stack\">{}{}\
             <div><button>{}</button></div></form>",
            tr!(
                "blackthorn's own key line is still in <b>{user}</b>'s <code>authorized_keys</code>. Once you \
                 remove it, only certificates, good for minutes, open this machine, and nothing kept on the hub \
                 does by itself.",
                user = h.user
            ),
            url_encode(&h.name),
            csrf(c),
            code_field(),
            t("Remove the key line"),
        )
    };
    format!(
        "<p>{} {key}</p>",
        t("SSH certificates: <span class=\"badge ok\">yes</span>. The spaces log in with a key that exists \
           only in memory and a certificate good for ten minutes (<a href=\"/settings#ca\">Settings</a>).")
    )
}

pub(super) fn logins_card(c: &Ctx, h: &HostView) -> String {
    let n = url_encode(&h.name);
    let setup_dialog = |label: &str, class: &str| {
        pop_dialog(
            c,
            &format!("/host/{n}/setup"),
            label,
            class,
            t("Logins of each space's own"),
            &format!(
                "<p class=\"hint\">{}</p>{}",
                tr!(
                    "blackthorn logs in to {machine} as <b>{user}</b> (root, or sudo without a password) and: \
                     installs sudo if missing, has sshd read the spaces' key lines from \
                     <code>/etc/ssh/blackthorn</code> (only root writes there), installs the logger that records \
                     every command where only root reads it, and checks for rootless Docker. Then it makes each \
                     space's logins. Linux only. Or run it yourself as root there: \
                     <code>sudo thorn host setup {machine} --print</code>.",
                    machine = h.name,
                    user = h.user
                ),
                code_field()
            ),
            t("Set up"),
        )
    };
    let mut b = String::new();
    if h.os != crate::state::Os::Linux && h.setup.is_none() {
        b.push_str(&format!(
            "<p>{}</p><p class=\"hint\">{}</p>",
            tr!(
                "{machine} runs {os}: its spaces log in as <b>{user}</b>, the login blackthorn was given, with all \
                 it may do (its files, its keys, sudo if it may use it without a password). Logins of each space's \
                 own (read-only, user, root for a time) are for Linux machines.",
                machine = h.name,
                os = h.os,
                user = h.user
            ),
            t("A login made for blackthorn alone, with only what its spaces need, keeps the rest of the machine \
               out of their reach."),
        ));
        return format!(
            "<section class=\"card\" id=\"logins\"><h2>{}</h2>{b}</section>",
            t("Logins")
        );
    }
    match h.setup {
        Some(at) => {
            b.push_str(&format!(
                "<p>{}</p><p class=\"hint\">{}</p>",
                tr!(
                    "Each space has logins of its own here: <b>bt-&lt;id&gt;</b>, an ordinary user with \
                     <code>/srv/&lt;space&gt;</code> and its own containers (root, when given, through sudo), and \
                     <b>bt-&lt;id&gt;-ro</b>, which reads logs and container status. blackthorn itself logs in as \
                     <b>{user}</b>; no space gets that login.",
                    user = h.user
                ),
                tr!(
                    "Set up {when}. Rootless Docker: {docker}. Every command the spaces run here is recorded in \
                     <code>/var/log/blackthorn/commands.log</code>, which only root reads.",
                    html when = when_utc(at),
                    docker = if h.rootless_docker {
                        t("yes")
                    } else {
                        t("no (only Debian and Ubuntu with Docker's packages for now)")
                    }
                )
            ));
            b.push_str(&ca_html(c, h));
            if !h.logins.is_empty() {
                let rows: String = h
                    .logins
                    .iter()
                    .map(|(sp, user, tier)| {
                        format!(
                            "<li><a href=\"/space/{}\">{}</a>: {} <span class=\"badge {}\">{}</span></li>",
                            url_encode(sp),
                            esc(sp),
                            esc(user),
                            match tier {
                                crate::state::Tier::ReadOnly => "ro",
                                crate::state::Tier::User => "user",
                                crate::state::Tier::Root => "admin",
                            },
                            esc(&tier_word(&tier.to_string()))
                        )
                    })
                    .collect();
                b.push_str(&format!("<ul class=\"plain\">{rows}</ul>"));
            }
            b.push_str(&setup_dialog(t("Set it up again…"), ""));
        }
        None if h.user == "root" => {
            b.push_str(&format!(
                "<p>{}</p><p class=\"hint\">{}</p>",
                t("blackthorn logs in as <b>root</b>, and its spaces do too: they have root or nothing. Set it up \
                   for logins of each space's own: each gets an ordinary user login and a read-only one, and root \
                   only for a time you choose."),
                if h.readonly.is_some() {
                    t("blackthorn tries this by itself every hour. Its shared read-only login of before goes once \
                       each space has its own.")
                } else {
                    t("blackthorn tries this by itself every hour.")
                }
            ));
            b.push_str(&setup_dialog(t("Set up…"), "primary"));
        }
        None => {
            b.push_str(&format!(
                "<p>{}</p><p class=\"hint\">{}</p>",
                tr!(
                    "blackthorn logs in as <b>{user}</b>, and its spaces do too: they can read and change \
                     everything that login can, its SSH keys too, and get no root. A login made for blackthorn \
                     alone is safer.",
                    user = h.user
                ),
                tr!(
                    "If {user} can use sudo without a password, set it up for logins of each space's own here. If \
                     not, run <code>sudo thorn host setup {machine} --print</code> on the hub, run what it prints \
                     as root on {machine} (it also lets blackthorn's key log in as root), then \
                     <code>sudo thorn host setup {machine} --verify</code>.",
                    user = h.user,
                    machine = h.name
                )
            ));
            b.push_str(&setup_dialog(t("Set up…"), ""));
        }
    }
    if let Some(p) = &h.clock {
        b.push_str(&format!("<p class=\"t-bad\">{}</p>", esc(&capital(p))));
    }
    if let Some(p) = &h.problem {
        b.push_str(&format!(
            "<p class=\"t-bad\">{}</p>",
            tr!("Setting it up failed: {problem}", problem = p)
        ));
    }
    if !h.pending.is_empty() {
        b.push_str(&format!(
            "<p class=\"t-bad\">{}</p>",
            tr!(
                "Still to do here, once it can be reached (tried every minute): {work}.",
                work = h.pending.join("; ")
            )
        ));
    }
    format!(
        "<section class=\"card\" id=\"logins\"><h2>{}</h2>{b}</section>",
        t("Logins")
    )
}

pub(super) fn host_post(
    c: &Ctx,
    name: &str,
    action: &str,
    form: &HashMap<String, String>,
) -> Reply {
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
                let mut m = trt!("{machine} is set up for logins of each space's own", machine = name);
                if !d.report.is_empty() {
                    m.push_str(&format!(" ({})", d.report.join("; ")));
                }
                if !d.waiting.is_empty() {
                    m.push_str(&trt!(
                        ". Not made yet for: {spaces} (tried again every minute)",
                        spaces = d.waiting.join(", ")
                    ));
                }
                m
            }),
        ),
        "limit-on" | "limit-off" => back(
            &format!("{here}#key"),
            get::<String>(
                c,
                Op::HostOpenFrom {
                    name: name.into(),
                    open: action == "limit-off",
                    code: f(form, "code").into(),
                },
            ),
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
            .map(|_| trt!("{machine} now takes only certificates from blackthorn", machine = name)),
        ),
        "check" => back(
            &here,
            get::<String>(c, Op::HostCheck { name: name.into() })
                .map(|os| trt!("blackthorn can log in to {machine} ({os})", machine = name, os = os)),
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
                Some(u) => trt!("blocked until {when} UTC", when = crate::ops::rfc3339(u)),
                None => t("blocked until you unblock it").into(),
            }),
        ),
        "unblock" => back(
            &here,
            get::<serde_json::Value>(c, Op::HostUnblock { name: name.into() })
                .map(|_| t("unblocked").into()),
        ),
        "rescan" => match get::<(Scan, bool)>(c, Op::HostRescan { name: name.into() }) {
            Ok((_, false)) => back(&here, Ok(t("host keys unchanged").into())),
            Ok((scan, true)) => {
                let b = format!(
                    "<p class=\"flash err\">{}</p>{}",
                    tr!(
                        "{machine}'s host keys changed. If you did not reinstall it or regenerate its keys, stop here.",
                        machine = name
                    ),
                    keys_confirm(
                        c,
                        name,
                        &scan,
                        &format!("{here}/rescan-confirm"),
                        "",
                        t("save the new keys"),
                        &here
                    )
                );
                Reply::Html(200, page(c, t("Host keys changed"), &b, &Flash::default()))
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
            .map(|_| t("new host keys saved").into()),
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
                        &trt!("move {name}", name = name),
                        &here,
                    );
                    Reply::Html(200, page(c, t("Check the machine"), &b, &Flash::default()))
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
                t("moved; replace its key line on the machine with the one below, then press Check").into()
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
                    Ok(trt!("renamed; its spaces now reach it as ssh {name}", name = new)),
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
                Ok(trt!(
                    "removed {machine}; delete its key line from its authorized_keys",
                    machine = name
                )),
            ),
            Err(e) => back(&here, Err(e)),
        },
        _ => back(&here, Err(t("unknown action").into())),
    }
}
