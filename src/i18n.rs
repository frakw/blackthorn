//! The web UI in other languages.
//!
//! Text people read is marked where it is written, in English, and that
//! English is the key of its translation in `src/i18n/<lang>.toml`:
//!
//! - `t("Activity")`: a message with nothing that changes;
//! - `tr!("Moved {chat} to {space}.", chat = id, space = name)`: one with
//!   parts that change. Each part has a name, so a translation can put it
//!   anywhere (`"已將 {chat} 搬到 {space}。"`). Values are HTML-escaped; a
//!   value that is already HTML is given as `html name = value`;
//! - `trt!(…)`: as `tr!`, for plain text (escaped where it is shown);
//! - `nt("…")`: marks text kept somewhere (a table, another module) and
//!   translated where it is shown, with `t` or `t_dyn`;
//! - in app.js and web/chat.jsx, `t("Copied")` and `t("Remove {name}", {name: a})`.
//!
//! A message is a whole sentence, inline markup and all (`<code>`, `<b>`,
//! `<a href="{url}">`), so each language can order it its own way. The
//! tests read the marked files and fail if any language lacks a message,
//! keeps one no longer used, or changes its `{parts}` or tags; see
//! `src/i18n/README.md` for adding or changing a translation.
//!
//! What people wrote (chats, terminals, code, names) is never translated,
//! nor what the hub's operations report (their errors are the command
//! line's too).

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::OnceLock;

/// The languages offered: code, and its name in itself.
pub const LANGS: &[(&str, &str)] = &[
    ("en", "English"),
    ("zh-TW", "繁體中文"),
    ("zh-CN", "简体中文"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("es", "Español"),
    ("fr", "Français"),
    ("de", "Deutsch"),
];

/// A language setting that leaves the choice to what comes next (the
/// hub's default, then the browser's).
pub const AUTO: &str = "auto";

const SOURCES: &[(&str, &str)] = &[
    ("zh-TW", include_str!("i18n/zh-TW.toml")),
    ("zh-CN", include_str!("i18n/zh-CN.toml")),
    ("ja", include_str!("i18n/ja.toml")),
    ("ko", include_str!("i18n/ko.toml")),
    ("es", include_str!("i18n/es.toml")),
    ("fr", include_str!("i18n/fr.toml")),
    ("de", include_str!("i18n/de.toml")),
];

/// The script the pages load: its messages go to the page with it.
const JS: &str = include_str!("assets/app.js");
/// The new chat view's source: what is built from it has other names.
const CHAT_JSX: &str = include_str!("../web/chat.jsx");

thread_local! {
    /// The language of what this thread is answering now.
    static CURRENT: Cell<&'static str> = const { Cell::new("en") };
}

/// Sets the language for what this thread renders next.
pub fn set(lang: &'static str) {
    CURRENT.with(|c| c.set(lang));
}

/// The language being rendered.
pub fn current() -> &'static str {
    CURRENT.with(|c| c.get())
}

type Catalog = HashMap<String, String>;

fn catalogs() -> &'static HashMap<&'static str, Catalog> {
    static ALL: OnceLock<HashMap<&'static str, Catalog>> = OnceLock::new();
    ALL.get_or_init(|| {
        SOURCES
            .iter()
            .map(|(lang, src)| (*lang, parse(src).unwrap_or_default()))
            .collect()
    })
}

fn parse(src: &str) -> Result<Catalog, toml::de::Error> {
    let mut table: Catalog = toml::from_str(src)?;
    table.retain(|_, v| !v.trim().is_empty());
    Ok(table)
}

fn lookup(lang: &str, en: &str) -> Option<&'static str> {
    catalogs().get(lang)?.get(en).map(String::as_str)
}

/// A message in the current language (English if it has none).
pub fn t(en: &'static str) -> &'static str {
    lookup(current(), en).unwrap_or(en)
}

/// Text marked with `nt` somewhere else, in the current language.
pub fn t_dyn(en: &str) -> String {
    lookup(current(), en).unwrap_or(en).to_string()
}

/// Marks a message translated where it is shown.
pub const fn nt(en: &'static str) -> &'static str {
    en
}

/// A message with its `{parts}` filled in. Parts not given stay as they
/// are, as does a `{` not starting one.
pub fn fill(template: &str, args: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let name = after
            .find('}')
            .map(|n| &after[..n])
            .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        match name.and_then(|n| args.iter().find(|(k, _)| *k == n)) {
            Some((k, v)) => {
                out.push_str(v);
                rest = &after[k.len() + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A message with parts: `tr!("Moved {chat} to {space}.", chat = id,
/// space = name)`. Values are escaped; `html name = value` is put in as
/// it is.
macro_rules! tr {
    (@arg $a:ident;) => {};
    (@arg $a:ident; html $k:ident = $v:expr $(, $($rest:tt)*)?) => {
        $a.push((stringify!($k), ($v).to_string()));
        $( $crate::i18n::tr!(@arg $a; $($rest)*); )?
    };
    (@arg $a:ident; $k:ident = $v:expr $(, $($rest:tt)*)?) => {
        $a.push((stringify!($k), $crate::map::esc(&($v).to_string())));
        $( $crate::i18n::tr!(@arg $a; $($rest)*); )?
    };
    ($en:literal $(,)?) => {
        $crate::i18n::t($en).to_string()
    };
    ($en:literal, $($rest:tt)+) => {{
        let mut args: Vec<(&'static str, String)> = Vec::new();
        $crate::i18n::tr!(@arg args; $($rest)+);
        $crate::i18n::fill($crate::i18n::t($en), &args)
    }};
}
pub(crate) use tr;

/// As `tr!`, for plain text (a flash message, a title): nothing escaped.
macro_rules! trt {
    ($en:literal, $($k:ident = $v:expr),+ $(,)?) => {
        $crate::i18n::fill(
            $crate::i18n::t($en),
            &[$((stringify!($k), ($v).to_string())),+],
        )
    };
}
pub(crate) use trt;

/// A language code offered, or None.
pub fn known(code: &str) -> Option<&'static str> {
    LANGS
        .iter()
        .map(|(c, _)| *c)
        .find(|c| c.eq_ignore_ascii_case(code))
}

/// The language for a request: the account's choice, else the hub's
/// default, else the first of the browser's Accept-Language this hub has,
/// else English. "auto" (or nothing) passes the choice on.
pub fn pick(account: Option<&str>, hub: Option<&str>, accept: Option<&str>) -> &'static str {
    for choice in [account, hub].into_iter().flatten() {
        if let Some(l) = known(choice) {
            return l;
        }
    }
    for tag in accept.unwrap_or("").split(',') {
        let tag = tag
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let l = match tag.as_str() {
            t if t.starts_with("zh-tw")
                || t.starts_with("zh-hk")
                || t.starts_with("zh-mo")
                || t.starts_with("zh-hant") =>
            {
                "zh-TW"
            }
            t if t.starts_with("zh") => "zh-CN",
            t if t.starts_with("ja") => "ja",
            t if t.starts_with("ko") => "ko",
            t if t.starts_with("es") => "es",
            t if t.starts_with("fr") => "fr",
            t if t.starts_with("de") => "de",
            t if t.starts_with("en") => "en",
            _ => continue,
        };
        return l;
    }
    "en"
}

/// The languages accounts chose, kept by the API (root) in a file of their
/// own: the accounts file refuses fields it does not know, so a newer one
/// would lock out an older blackthorn after a downgrade.
type Chosen = std::collections::BTreeMap<String, String>;

fn chosen() -> Chosen {
    std::fs::read_to_string(crate::paths::WEB_LANGS_FILE)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// The language an account chose, if it chose one.
pub fn account_lang(user: &str) -> Option<String> {
    chosen().remove(user)
}

/// Keeps an account's choice: a language code, or "auto" to leave it to
/// the hub's default and the browser. `rename` moves it to a new name.
pub fn set_account_lang(user: &str, lang: &str, rename: Option<&str>) -> anyhow::Result<()> {
    let mut all = chosen();
    let old = all.remove(user);
    if let Some(new) = rename {
        if let Some(l) = old {
            all.insert(new.to_string(), l);
        }
    } else if lang != AUTO {
        let l = known(lang).ok_or_else(|| anyhow::anyhow!("no such language: {lang}"))?;
        all.insert(user.to_string(), l.to_string());
    }
    crate::sys::write_file(
        std::path::Path::new(crate::paths::WEB_LANGS_FILE),
        &serde_json::to_string_pretty(&all)?,
        0o600,
        None,
    )
}

/// The script's messages in the current language, as a JSON object for
/// the page (empty in English).
pub fn js_messages() -> String {
    static KEYS: OnceLock<Vec<String>> = OnceLock::new();
    let lang = current();
    if lang == "en" {
        return "{}".into();
    }
    let keys = KEYS.get_or_init(|| {
        let mut all = marked(JS, false);
        all.extend(marked(CHAT_JSX, false));
        all
    });
    let map: serde_json::Map<String, serde_json::Value> = keys
        .iter()
        .filter_map(|k| Some((k.clone(), lookup(lang, k)?.to_string().into())))
        .collect();
    // In a <script> element: no "</" may close it early.
    serde_json::Value::Object(map)
        .to_string()
        .replace("</", "<\\/")
}

/// The messages marked in a source file: the string literal right after
/// `t(`, `tr!(`, `trt!(`, `nt(` or `t_dyn(` (Rust), or `t(` (JavaScript).
fn marked(src: &str, rust: bool) -> Vec<String> {
    let marks: &[&str] = if rust {
        &["t(", "tr!(", "trt!(", "nt(", "t_dyn("]
    } else {
        &["t("]
    };
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some(m) = marks.iter().find(|m| b[i..].starts_with(m.as_bytes())) else {
            i += 1;
            continue;
        };
        let before = i.checked_sub(1).map(|j| b[j]);
        let word = before.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.');
        // A function's definition is not a use.
        let def = src[..i].ends_with("fn ") || src[..i].ends_with("function ");
        let mut j = i + m.len();
        i += 1;
        if word || def {
            continue;
        }
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if let Some((text, end)) = literal(src, j, rust) {
            out.push(text);
            i = end;
        }
    }
    out
}

/// The string literal starting at `at` (Rust: plain or raw; JavaScript:
/// double-quoted), unescaped, and where it ends.
fn literal(src: &str, at: usize, rust: bool) -> Option<(String, usize)> {
    let rest = &src[at..];
    if rust && (rest.starts_with("r\"") || rest.starts_with("r#")) {
        let hashes = rest[1..].chars().take_while(|c| *c == '#').count();
        let open = 1 + hashes + 1;
        if rest.as_bytes().get(open - 1) != Some(&b'"') {
            return None;
        }
        let close = format!("\"{}", "#".repeat(hashes));
        let n = rest[open..].find(&close)?;
        return Some((
            rest[open..open + n].to_string(),
            at + open + n + close.len(),
        ));
    }
    if !rest.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = rest[1..].char_indices();
    while let Some((k, c)) = chars.next() {
        match c {
            '"' => return Some((out, at + 1 + k + 1)),
            '\\' => {
                let (_, e) = chars.next()?;
                match e {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    '\n' if rust => {
                        // A line continued: the next line's indent goes.
                        while chars.clone().next().is_some_and(|(_, w)| w.is_whitespace()) {
                            chars.next();
                        }
                    }
                    'u' => {
                        let hex: String = if rust {
                            chars.next();
                            chars
                                .by_ref()
                                .map(|(_, h)| h)
                                .take_while(|h| *h != '}')
                                .collect()
                        } else {
                            chars.by_ref().take(4).map(|(_, h)| h).collect()
                        };
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            }
            c => out.push(c),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every file with marked messages.
    const MARKED: &[(&str, bool)] = &[
        (include_str!("web.rs"), true),
        (include_str!("web/bridged.rs"), true),
        (include_str!("web/chats.rs"), true),
        (include_str!("web/claude_chat.rs"), true),
        (include_str!("web/hosts.rs"), true),
        (include_str!("web/login.rs"), true),
        (include_str!("web/overview.rs"), true),
        (include_str!("web/settings.rs"), true),
        (include_str!("web/space.rs"), true),
        (include_str!("web/space_post.rs"), true),
        (include_str!("map.rs"), true),
        (include_str!("ops.rs"), true),
        (include_str!("ops/chats.rs"), true),
        (include_str!("ops/hosts.rs"), true),
        (include_str!("ops/install.rs"), true),
        (include_str!("ops/settings.rs"), true),
        (include_str!("ops/sign_in.rs"), true),
        (include_str!("ops/space.rs"), true),
        (include_str!("ops/tailscale.rs"), true),
        (include_str!("ops/tick.rs"), true),
        (include_str!("ops/update.rs"), true),
        (include_str!("assets/app.js"), false),
        (CHAT_JSX, false),
    ];

    fn all_messages() -> BTreeSet<String> {
        MARKED
            .iter()
            .flat_map(|(src, rust)| marked(src, *rust))
            .collect()
    }

    fn parts(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(i) = rest.find('{') {
            let after = &rest[i + 1..];
            match after.find('}').map(|n| &after[..n]) {
                Some(n)
                    if !n.is_empty()
                        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
                {
                    out.insert(n.to_string());
                    rest = &after[n.len() + 1..];
                }
                _ => rest = after,
            }
        }
        out
    }

    fn tags(s: &str) -> Vec<String> {
        let mut v: Vec<String> = s
            .split('<')
            .skip(1)
            .filter_map(|p| p.split_once('>').map(|(t, _)| t.to_string()))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn every_language_has_every_message() {
        let all = all_messages();
        assert!(all.len() > 100, "only {} messages found", all.len());
        let mut problems = Vec::new();
        for (lang, src) in SOURCES {
            let table: HashMap<String, String> = match toml::from_str(src) {
                Ok(t) => t,
                Err(e) => {
                    problems.push(format!("{lang}: not valid TOML: {e}"));
                    continue;
                }
            };
            for m in &all {
                match table.get(m) {
                    None => problems.push(format!("{lang}: missing {m:?}")),
                    Some(v) if v.trim().is_empty() => problems.push(format!("{lang}: empty {m:?}")),
                    Some(v) => {
                        if parts(v) != parts(m) {
                            problems.push(format!("{lang}: {{parts}} differ in {m:?}"));
                        }
                        if tags(v) != tags(m) {
                            problems.push(format!("{lang}: tags differ in {m:?}"));
                        }
                        if v.contains('"') && !m.contains('"') {
                            problems.push(format!("{lang}: a \" in the translation of {m:?}"));
                        }
                    }
                }
            }
            for k in table.keys() {
                if !all.contains(k) {
                    problems.push(format!("{lang}: no longer used: {k:?}"));
                }
            }
        }
        assert!(
            problems.is_empty(),
            "{} problems (tests/i18n/missing.py LANG lists what to add):\n{}",
            problems.len(),
            problems.join("\n")
        );
    }

    #[test]
    fn finds_marked_messages() {
        let src = "let a = t(\"Hello\"); x.t(\"no\"); fn t(en: &str) {}\n\
                   tr!(\n  \"Moved {chat} \\\n     to {space}.\", chat = c);\n\
                   const M: &str = nt(r#\"Say \"hi\"\"#); not_t(\"no\");";
        assert_eq!(
            marked(src, true),
            vec!["Hello", "Moved {chat} to {space}.", "Say \"hi\""]
        );
        let js = "b.textContent = t(\"Copied\"); function t(s, a) {} t(\"A \\u2026\")";
        assert_eq!(marked(js, false), vec!["Copied", "A \u{2026}"]);
    }

    #[test]
    fn fills_parts() {
        let args = [("chat", "1a".to_string()), ("space", "fig".to_string())];
        assert_eq!(
            fill("已將 {chat} 搬到 {space}。", &args),
            "已將 1a 搬到 fig。"
        );
        assert_eq!(fill("{x} {chat} {", &args), "{x} 1a {");
        set("en");
        let name = "<b>";
        assert_eq!(
            tr!("Moved {chat} to {space}.", chat = "1a", space = name),
            "Moved 1a to &lt;b&gt;."
        );
        assert_eq!(
            tr!("Moved {chat} to {space}.", chat = "1a", html space = name),
            "Moved 1a to <b>."
        );
    }

    #[test]
    fn translates_in_the_current_language() {
        set("zh-TW");
        assert_ne!(t("Activity"), "Activity");
        assert_eq!(t("not a message"), "not a message");
        set("en");
        assert_eq!(t("Activity"), "Activity");
        assert_eq!(js_messages(), "{}");
        set("fr");
        assert!(js_messages().contains("\"Copied\""));
        set("en");
    }

    #[test]
    fn picks_a_language() {
        assert_eq!(pick(Some("fr"), Some("de"), Some("ja")), "fr");
        assert_eq!(pick(Some("auto"), Some("de"), Some("ja")), "de");
        assert_eq!(pick(None, Some("auto"), Some("ja,en;q=0.5")), "ja");
        assert_eq!(pick(None, None, Some("zh-Hant-TW")), "zh-TW");
        assert_eq!(pick(None, None, Some("zh-CN,zh;q=0.9")), "zh-CN");
        assert_eq!(pick(None, None, Some("pt-BR, de;q=0.8")), "de");
        assert_eq!(pick(None, None, Some("pt-BR")), "en");
        assert_eq!(pick(Some("xx"), None, None), "en");
    }
}
