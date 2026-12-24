//! The settings of config.toml that `thorn config` and the Settings page change.

use super::*;

/// The settings the web UI and `thorn config` can change, with what they
/// mean. Everything else stays in config.toml.
pub const SETTINGS: &[(&str, &str)] = &[
    (
        "inbound.admin_from",
        crate::i18n::nt(
            "Your devices: only these addresses may connect to the hub's SSH and web UI. \
             Empty: anything that can reach the hub may try.",
        ),
    ),
    (
        "never_manage",
        crate::i18n::nt(
            "Machines blackthorn must never manage, such as your tailnet's control server. \
             Their connections to the hub are dropped.",
        ),
    ),
    (
        "inbound.deny_from",
        crate::i18n::nt(
            "More addresses whose connections to the hub are always dropped.",
        ),
    ),
    (
        "web.listen",
        crate::i18n::nt(
            "Where the web UI listens, as address:port, e.g. the hub's tailnet address :7180.",
        ),
    ),
    (
        "web.session_hours",
        crate::i18n::nt(
            "How long a web login lasts, in hours (1 to 720), and a browser's unlock to type into chats.",
        ),
    ),
    (
        "web.idle_logout",
        crate::i18n::nt(
            "Log out of the web UI after a while without use (true or false).",
        ),
    ),
    (
        "web.idle_minutes",
        crate::i18n::nt(
            "How long without use, with web.idle_logout, in minutes (1 to 1440).",
        ),
    ),
    (
        "keep.chat_idle_hours",
        crate::i18n::nt(
            "Close a Claude chat's window on the hub after this many hours without a word in it \
             (0: never). It stays in the lists; Continue opens it again.",
        ),
    ),
    (
        "keep.archive_days",
        crate::i18n::nt(
            "Delete what a deleted space left on the hub after this many days (0: never).",
        ),
    ),
    (
        "keep.upload_days",
        crate::i18n::nt(
            "Delete files sent to chats after this many days (0: never).",
        ),
    ),
    (
        "ssh_from",
        crate::i18n::nt(
            "The hub's own addresses for from=\"...\" in key lines. Empty: found for each machine.",
        ),
    ),
    (
        "egress.https_anywhere",
        crate::i18n::nt(
            "Spaces may open HTTPS to the internet (true or false): any public address, never a \
             private, tailnet or link-local one. Claude Code needs it.",
        ),
    ),
    (
        "web.language",
        crate::i18n::nt(
            "The web UI's language for the login page and for accounts that chose none: auto \
             (each browser's own), or en, zh-TW, zh-CN, ja, ko, es, fr, de.",
        ),
    ),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Setting {
    pub key: String,
    pub value: String,
    pub help: String,
}

pub fn config_show() -> Result<Vec<Setting>> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    Ok(SETTINGS
        .iter()
        .map(|(k, h)| Setting {
            key: k.to_string(),
            value: setting_value(&cfg, k),
            help: h.to_string(),
        })
        .collect())
}

pub(super) fn setting_value(cfg: &Config, key: &str) -> String {
    fn list<T: ToString>(v: &[T]) -> String {
        v.iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
    match key {
        "inbound.admin_from" => list(&cfg.inbound.admin_from),
        "never_manage" => list(&cfg.never_manage),
        "inbound.deny_from" => list(&cfg.inbound.deny_from),
        "web.listen" => list(&cfg.web.listen),
        "web.session_hours" => cfg.web.session_hours.to_string(),
        "web.idle_logout" => cfg.web.idle_logout.to_string(),
        "web.idle_minutes" => cfg.web.idle_minutes.to_string(),
        "web.language" => cfg.web.language.clone(),
        "keep.chat_idle_hours" => cfg.keep.chat_idle_hours.to_string(),
        "keep.archive_days" => cfg.keep.archive_days.to_string(),
        "keep.upload_days" => cfg.keep.upload_days.to_string(),
        "ssh_from" => list(&cfg.ssh_from),
        "egress.https_anywhere" => cfg.egress.https_anywhere.to_string(),
        _ => String::new(),
    }
}

pub(super) fn parse_bool(key: &str, value: &str) -> Result<bool> {
    Ok(match value {
        "true" | "yes" | "on" => true,
        "false" | "no" | "off" => false,
        _ => bail!("{key} is true or false, not {value:?}"),
    })
}

/// Addresses separated by commas or spaces; empty is an empty list.
pub(super) fn parse_list<T: std::str::FromStr>(key: &str, value: &str) -> Result<Vec<T>>
where
    T::Err: std::fmt::Display,
{
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<T>().map_err(|e| anyhow!("{key}: {s:?}: {e}")))
        .collect()
}

pub(super) fn toml_list<T: ToString>(v: &[T]) -> toml_edit::Item {
    let mut a = toml_edit::Array::new();
    for x in v {
        a.push(x.to_string());
    }
    toml_edit::value(a)
}

/// What a settings change did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigChange {
    pub changed: Vec<String>,
    /// The web UI's new addresses, when it moved (it restarts on them).
    pub web_moved: Option<Vec<String>>,
}

/// Changes settings (`key`, `value` pairs) in config.toml, keeping its
/// comments, and applies them. Refused if it would lock out `client` (the
/// address of whoever asks) or make a managed machine an admin device.
/// `from_web`: the web UI may not turn itself off.
pub fn config_set(
    changes: &[(String, String)],
    client: Option<IpAddr>,
    from_web: bool,
) -> Result<ConfigChange> {
    let ctx = Ctx::open()?;
    let text = std::fs::read_to_string(paths::CONFIG_FILE).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .with_context(|| format!("reading {}", paths::CONFIG_FILE))?;
    let mut cfg = ctx.cfg.clone();
    let mut out = ConfigChange::default();
    for (key, value) in changes {
        let value = value.trim();
        match key.as_str() {
            "inbound.admin_from" => {
                cfg.inbound.admin_from = parse_list(key, value)?;
                doc["inbound"]["admin_from"] = toml_list(&cfg.inbound.admin_from);
            }
            "never_manage" => {
                cfg.never_manage = parse_list(key, value)?;
                doc["never_manage"] = toml_list(&cfg.never_manage);
            }
            "inbound.deny_from" => {
                cfg.inbound.deny_from = parse_list(key, value)?;
                doc["inbound"]["deny_from"] = toml_list(&cfg.inbound.deny_from);
            }
            "web.listen" => {
                cfg.web.listen = parse_list::<SocketAddr>(key, value)?;
                doc["web"]["listen"] = toml_list(&cfg.web.listen);
            }
            "web.language" => {
                let v = value.trim();
                cfg.web.language = if v.is_empty() || v.eq_ignore_ascii_case(crate::i18n::AUTO) {
                    crate::i18n::AUTO.to_string()
                } else {
                    crate::i18n::known(v)
                        .with_context(|| {
                            format!("{key} is auto or one of en, zh-TW, zh-CN, ja, ko, es, fr, de")
                        })?
                        .to_string()
                };
                doc["web"]["language"] = toml_edit::value(cfg.web.language.as_str());
            }
            "web.idle_logout" => {
                cfg.web.idle_logout = parse_bool(key, value)?;
                doc["web"]["idle_logout"] = toml_edit::value(cfg.web.idle_logout);
            }
            "web.idle_minutes" => {
                cfg.web.idle_minutes = value
                    .parse()
                    .ok()
                    .filter(|m| (1..=1440).contains(m))
                    .with_context(|| format!("{key} is a number of minutes, 1 to 1440"))?;
                doc["web"]["idle_minutes"] = toml_edit::value(i64::from(cfg.web.idle_minutes));
            }
            "web.session_hours" => {
                cfg.web.session_hours = value
                    .parse()
                    .ok()
                    .filter(|h| (1..=720).contains(h))
                    .with_context(|| format!("{key} is a number of hours, 1 to 720"))?;
                doc["web"]["session_hours"] = toml_edit::value(i64::from(cfg.web.session_hours));
            }
            "keep.chat_idle_hours" | "keep.archive_days" | "keep.upload_days" => {
                let n: u32 = value
                    .parse()
                    .ok()
                    .filter(|n| *n <= 3650)
                    .with_context(|| format!("{key} is a number, 0 (never) to 3650"))?;
                let field = key.trim_start_matches("keep.");
                match field {
                    "chat_idle_hours" => cfg.keep.chat_idle_hours = n,
                    "archive_days" => cfg.keep.archive_days = n,
                    _ => cfg.keep.upload_days = n,
                }
                // Back at 0 it leaves the file, as one never set.
                if n == 0 {
                    if let Some(t) = doc.get_mut("keep").and_then(|k| k.as_table_like_mut()) {
                        t.remove(field);
                    }
                    if doc
                        .get("keep")
                        .and_then(|k| k.as_table_like())
                        .is_some_and(|t| t.is_empty())
                    {
                        doc.remove("keep");
                    }
                } else {
                    doc["keep"][field] = toml_edit::value(i64::from(n));
                }
            }
            "ssh_from" => {
                cfg.ssh_from = parse_list(key, value)?;
                doc["ssh_from"] = toml_list(&cfg.ssh_from);
            }
            "egress.https_anywhere" => {
                cfg.egress.https_anywhere = parse_bool(key, value)?;
                doc["egress"]["https_anywhere"] = toml_edit::value(cfg.egress.https_anywhere);
            }
            _ => bail!("unknown setting {key:?}; `thorn config show` lists them"),
        }
        if !out.changed.contains(key) {
            out.changed.push(key.clone());
        }
    }
    check_settings(&cfg, &ctx.state, client, from_web, &local_addresses())?;
    let new_text = doc.to_string();
    let parsed: Config = toml::from_str(&new_text)
        .with_context(|| format!("the change would break {}", paths::CONFIG_FILE))?;
    if parsed != cfg {
        bail!(
            "the change was not written as expected; edit {} by hand",
            paths::CONFIG_FILE
        );
    }
    sys::write_file(Path::new(paths::CONFIG_FILE), &new_text, 0o600, None)?;
    apply::firewall_rules(&cfg, &ctx.state, ctx.now, true)?;
    apply::everything(&cfg, &ctx.state, ctx.now)?;
    if cfg.web.listen != ctx.cfg.web.listen {
        out.web_moved = Some(
            cfg.web
                .listen
                .iter()
                .map(|a| format!("http://{a}/"))
                .collect(),
        );
    }
    Ok(out)
}

pub(super) fn check_settings(
    cfg: &Config,
    state: &State,
    client: Option<IpAddr>,
    from_web: bool,
    local: &[IpAddr],
) -> Result<()> {
    for (n, h) in &state.hosts {
        if cfg.inbound.admin_from.contains(&h.address) {
            bail!(
                "{} is machine {n}: a managed machine must never be able to reach the hub, \
                 so it cannot be an admin device",
                h.address
            );
        }
        if cfg.never_manage.contains(&h.address) {
            bail!(
                "{} is machine {n}, which blackthorn manages; remove it first (thorn host rm {n})",
                h.address
            );
        }
    }
    if let Some(c) = client {
        let shut_out = (!cfg.inbound.admin_from.is_empty() && !cfg.inbound.admin_from.contains(&c))
            || cfg.inbound.deny_from.contains(&c)
            || cfg.never_manage.contains(&c);
        if shut_out {
            bail!(
                "this would lock you out: you are connected from {c}, which would no longer be \
                 let in. Add {c} to inbound.admin_from, or make this change from the hub's console"
            );
        }
    }
    if from_web && cfg.web.listen.is_empty() {
        bail!("the web UI cannot turn itself off; use `sudo thorn web disable` on the hub");
    }
    if !local.is_empty() {
        for a in &cfg.web.listen {
            if !a.ip().is_unspecified() && !local.contains(&a.ip()) {
                bail!(
                    "{} is not an address of this machine; the web UI could not listen there",
                    a.ip()
                );
            }
        }
    }
    Ok(())
}

/// This machine's own addresses (empty if `ip` cannot tell).
pub(super) fn local_addresses() -> Vec<IpAddr> {
    sys::output("ip", &["-o", "addr", "show"])
        .map(|o| parse_ip_addr(&o))
        .unwrap_or_default()
}

pub(super) fn parse_ip_addr(out: &str) -> Vec<IpAddr> {
    out.lines()
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            let i = w.iter().position(|x| *x == "inet" || *x == "inet6")?;
            w.get(i + 1)?.split('/').next()?.parse().ok()
        })
        .collect()
}
