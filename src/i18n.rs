//! The web UI in other languages.
//!
//! Pages are written in English. Before one is sent, its text is looked up
//! in the catalog of the language the browser chose (`src/i18n/<lang>.toml`,
//! built in), keyed by the English as it appears in the page:
//!
//! - a whole element's content at once, inline markup and all, when it
//!   holds no blocks (`<p>`, a button, a label…): `"Remote Control is off:
//!   reached only from <code>sudo thorn attach</code>."` translates as one
//!   sentence, in the other language's word order;
//! - else each piece of text on its own, and the attributes people read
//!   (placeholder, title, aria-label, alt, data-confirm).
//!
//! A key may hold `{}` for a part that changes (a name, a number): what it
//! stands for goes where the translation has `{}` (or `{1}`, `{2}`… to put
//! them in another order), translated too if the catalog knows it.
//! Whitespace counts as one space. Anything not in the catalog stays in
//! English. What people wrote (chats, terminals, code, anything marked
//! `translate="no"`) is never touched.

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

/// The cookie that keeps a browser's choice.
pub const COOKIE: &str = "bt_lang";

const SOURCES: &[(&str, &str)] = &[
    ("zh-TW", include_str!("i18n/zh-TW.toml")),
    ("zh-CN", include_str!("i18n/zh-CN.toml")),
    ("ja", include_str!("i18n/ja.toml")),
    ("ko", include_str!("i18n/ko.toml")),
    ("es", include_str!("i18n/es.toml")),
    ("fr", include_str!("i18n/fr.toml")),
    ("de", include_str!("i18n/de.toml")),
];

#[derive(Default)]
struct Catalog {
    exact: HashMap<String, String>,
    /// Keys with `{}`: their fixed pieces, and the translation.
    patterns: Vec<(Vec<String>, String)>,
}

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
    let table: HashMap<String, String> = toml::from_str(src)?;
    let mut c = Catalog::default();
    for (k, v) in table {
        let k = normal(&k);
        if v.trim().is_empty() {
            continue;
        }
        if k.contains("{}") {
            c.patterns
                .push((k.split("{}").map(String::from).collect(), v));
        } else {
            c.exact.insert(k, v);
        }
    }
    // Longer keys first: the more particular wins.
    c.patterns
        .sort_by_key(|(p, _)| std::cmp::Reverse(p.iter().map(String::len).sum::<usize>()));
    Ok(c)
}

/// Whitespace as one space, and none at the ends.
fn normal(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A language code offered, or None.
pub fn known(code: &str) -> Option<&'static str> {
    LANGS
        .iter()
        .map(|(c, _)| *c)
        .find(|c| c.eq_ignore_ascii_case(code))
}

/// The language for a request: the browser's choice (cookie), else the
/// first of its Accept-Language this hub has, else English.
pub fn pick(cookie: Option<&str>, accept: Option<&str>) -> &'static str {
    if let Some(l) = cookie.and_then(known) {
        return l;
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

/// The translation of one piece of text (as it is in the page), if the
/// language's catalog has it.
pub fn tr(lang: &str, text: &str) -> Option<String> {
    let c = catalogs().get(lang)?;
    let key = normal(text);
    if key.is_empty() {
        return None;
    }
    if let Some(t) = c.exact.get(&key) {
        return Some(t.clone());
    }
    for (pieces, t) in &c.patterns {
        if let Some(caps) = capture(pieces, &key) {
            let caps: Vec<String> = caps
                .into_iter()
                .map(|x| c.exact.get(x).cloned().unwrap_or_else(|| x.to_string()))
                .collect();
            return Some(fill(t, &caps));
        }
    }
    None
}

/// What the `{}` between `pieces` stand for in `text`, if it fits.
fn capture<'a>(pieces: &[String], text: &'a str) -> Option<Vec<&'a str>> {
    let (first, rest) = pieces.split_first()?;
    let mut s = text.strip_prefix(first.as_str())?;
    let mut caps = Vec::new();
    for (i, p) in rest.iter().enumerate() {
        let last = i == rest.len() - 1;
        let at = if last {
            if !s.ends_with(p.as_str()) {
                return None;
            }
            s.len() - p.len()
        } else if p.is_empty() {
            return None;
        } else {
            s.find(p.as_str())?
        };
        let cap = &s[..at];
        if cap.is_empty() {
            return None;
        }
        caps.push(cap);
        s = &s[at + p.len()..];
    }
    Some(caps)
}

/// The translation with what the `{}` stood for: in order, or by `{N}`.
fn fill(t: &str, caps: &[String]) -> String {
    let mut out = String::new();
    let mut next = 0;
    let mut rest = t;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if after[..close].chars().all(|c| c.is_ascii_digit()) => {
                let n: usize = if close == 0 {
                    next += 1;
                    next
                } else {
                    after[..close].parse().unwrap_or(0)
                };
                out.push_str(caps.get(n.wrapping_sub(1)).map_or("", |c| c.as_str()));
                rest = &after[close + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[derive(Debug, PartialEq)]
enum Tok<'a> {
    Open(&'a str, &'a str),
    Close(&'a str, &'a str),
    Text(&'a str),
    /// Comments, the doctype, a void tag's like.
    Other(&'a str),
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];
/// What is never translated, nor anything in it.
const RAW: &[&str] = &[
    "script", "style", "pre", "code", "textarea", "svg", "kbd", "samp",
];
/// What a translated whole may not hold.
const BLOCK: &[&str] = &[
    "div", "p", "ul", "ol", "li", "section", "form", "table", "tr", "td", "th", "details",
    "summary", "select", "option", "pre", "h1", "h2", "h3", "h4", "nav", "header", "main",
    "article", "label", "textarea", "input", "button", "dl", "dt", "dd", "fieldset", "img", "br",
    "hr", "svg",
];
/// What is translated as a whole when it can be.
const WHOLE: &[&str] = &[
    "p", "h1", "h2", "h3", "h4", "label", "button", "summary", "li", "a", "th", "td", "option",
    "span", "legend", "dt", "dd", "title", "small", "em", "strong", "b", "div",
];
const ATTRS: &[&str] = &["placeholder", "title", "aria-label", "alt", "data-confirm"];

fn tokens(html: &str) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    let b = html.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'<' {
            let Some(end) = tag_end(html, i) else {
                out.push(Tok::Text(&html[i..]));
                break;
            };
            let raw = &html[i..end];
            let inner = &raw[1..raw.len() - 1];
            let name_of = |s: &str| {
                s.split(|c: char| c.is_whitespace() || c == '/' || c == '>')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase()
            };
            if let Some(rest) = inner.strip_prefix('/') {
                let n = name_of(rest);
                out.push(Tok::Close(name_in(&n, raw), raw));
            } else if inner.starts_with('!') || inner.starts_with('?') {
                out.push(Tok::Other(raw));
            } else {
                let n = name_of(inner);
                if VOID.contains(&n.as_str()) || inner.ends_with('/') {
                    out.push(Tok::Other(raw));
                } else {
                    out.push(Tok::Open(name_in(&n, raw), raw));
                }
            }
            i = end;
        } else {
            let next = html[i..].find('<').map_or(b.len(), |n| i + n);
            out.push(Tok::Text(&html[i..next]));
            i = next;
        }
    }
    out
}

/// The tag's name, as a slice of its own text (names are ASCII; HTML here
/// is ours, in lower case).
fn name_in<'a>(name: &str, raw: &'a str) -> &'a str {
    let start = raw.find(|c: char| c.is_ascii_alphanumeric()).unwrap_or(0);
    let s = &raw[start..];
    if s.len() >= name.len() && s[..name.len()].eq_ignore_ascii_case(name) {
        &s[..name.len()]
    } else {
        ""
    }
}

/// Where a tag that starts at `i` ends (past its '>'), minding quotes.
fn tag_end(html: &str, i: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (j, &c) in html.as_bytes().iter().enumerate().skip(i + 1) {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'>' => return Some(j + 1),
            None => {}
        }
    }
    None
}

fn no_translate(raw: &str) -> bool {
    raw.contains("translate=\"no\"")
}

/// The index of the token closing the element opened at `i`.
fn closing(toks: &[Tok<'_>], i: usize) -> Option<usize> {
    let Tok::Open(name, _) = toks[i] else {
        return None;
    };
    let mut depth = 0;
    for (j, t) in toks.iter().enumerate().skip(i) {
        match t {
            Tok::Open(n, _) if n.eq_ignore_ascii_case(name) => depth += 1,
            Tok::Close(n, _) if n.eq_ignore_ascii_case(name) => {
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => {}
        }
    }
    None
}

fn raw_of<'a>(t: &Tok<'a>) -> &'a str {
    match t {
        Tok::Open(_, r) | Tok::Close(_, r) | Tok::Text(r) | Tok::Other(r) => *r,
    }
}

/// A tag with the attributes people read translated.
fn attrs(lang: &str, raw: &str, out: &mut String) {
    if !ATTRS.iter().any(|a| raw.contains(&format!("{a}=\""))) {
        out.push_str(raw);
        return;
    }
    let mut rest = raw;
    while let Some(at) = ATTRS
        .iter()
        .filter_map(|a| {
            let pat = format!(" {a}=\"");
            rest.find(&pat).map(|i| i + pat.len())
        })
        .min()
    {
        out.push_str(&rest[..at]);
        let after = &rest[at..];
        let end = after.find('"').unwrap_or(after.len());
        let value = &after[..end];
        match tr(lang, value) {
            Some(t) => out.push_str(&t.replace('"', "&quot;")),
            None => out.push_str(value),
        }
        rest = &after[end..];
    }
    out.push_str(rest);
}

/// The page in `lang` (as it is for English, or a language with nothing
/// for it).
pub fn html(lang: &str, page: &str) -> String {
    walk(lang, page, &mut |_| {})
}

/// The text of a page that has no translation in `lang`, for translators.
pub fn missing(lang: &str, page: &str) -> Vec<String> {
    let mut out = Vec::new();
    walk(lang, page, &mut |s| {
        if s.chars().any(|c| c.is_alphabetic()) && !out.contains(&s) {
            out.push(s);
        }
    });
    out
}

fn walk(lang: &str, page: &str, miss: &mut dyn FnMut(String)) -> String {
    if !catalogs().contains_key(lang) {
        return page.to_string();
    }
    let toks = tokens(page);
    let mut out = String::with_capacity(page.len() + page.len() / 4);
    let mut i = 0;
    while i < toks.len() {
        match &toks[i] {
            Tok::Open(name, raw) if RAW.contains(name) || no_translate(raw) => {
                let end = closing(&toks, i).unwrap_or(toks.len() - 1);
                for t in &toks[i..=end] {
                    out.push_str(raw_of(t));
                }
                i = end + 1;
                continue;
            }
            Tok::Open(name, raw) if WHOLE.contains(name) => {
                if let Some(end) = closing(&toks, i) {
                    let inner = &toks[i + 1..end];
                    let blocks = inner.iter().any(|t| match t {
                        Tok::Open(n, _) => BLOCK.contains(n),
                        Tok::Other(r) => BLOCK.iter().any(|b| r.starts_with(&format!("<{b}"))),
                        _ => false,
                    });
                    let has_markup = inner.iter().any(|t| !matches!(t, Tok::Text(_)));
                    if !blocks && has_markup {
                        let text: String = inner.iter().map(raw_of).collect();
                        if let Some(t) = tr(lang, &text) {
                            attrs(lang, raw, &mut out);
                            out.push_str(&t);
                            out.push_str(raw_of(&toks[end]));
                            i = end + 1;
                            continue;
                        }
                        let n = normal(&text);
                        if n.chars().any(|c| c.is_alphabetic()) {
                            miss(n);
                            // Its pieces are not asked for on their own.
                            attrs(lang, raw, &mut out);
                            for t in inner {
                                match t {
                                    Tok::Text(s) => out.push_str(s),
                                    other => attrs(lang, raw_of(other), &mut out),
                                }
                            }
                            out.push_str(raw_of(&toks[end]));
                            i = end + 1;
                            continue;
                        }
                    }
                }
                attrs(lang, raw, &mut out);
            }
            Tok::Open(_, raw) | Tok::Other(raw) => attrs(lang, raw, &mut out),
            Tok::Close(_, raw) => out.push_str(raw),
            Tok::Text(s) => {
                let key = normal(s);
                match tr(lang, &key) {
                    Some(t) if !key.is_empty() => {
                        let lead = &s[..s.len() - s.trim_start().len()];
                        let trail = &s[s.trim_end().len()..];
                        out.push_str(lead);
                        out.push_str(&t);
                        out.push_str(trail);
                    }
                    _ => {
                        if !key.is_empty() {
                            miss(key);
                        }
                        out.push_str(s);
                    }
                }
            }
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat(src: &str) -> Catalog {
        parse(src).unwrap()
    }

    #[test]
    fn catalogs_parse() {
        for (lang, src) in SOURCES {
            let c = parse(src).unwrap_or_else(|e| panic!("{lang}: {e}"));
            // A translation keeps the markup of its key, and its {}.
            for (k, v) in &c.exact {
                assert_eq!(
                    k.matches('<').count(),
                    v.matches('<').count(),
                    "{lang}: {k}"
                );
            }
            for (p, v) in &c.patterns {
                let n = p.len() - 1;
                let used = v.matches("{}").count()
                    + (1..=n).filter(|i| v.contains(&format!("{{{i}}}"))).count();
                assert!(used >= n.min(1), "{lang}: {p:?} -> {v}");
            }
        }
    }

    #[test]
    fn picks_a_language() {
        assert_eq!(pick(Some("ja"), Some("de")), "ja");
        assert_eq!(pick(Some("xx"), Some("zh-TW,zh;q=0.9")), "zh-TW");
        assert_eq!(pick(None, Some("zh-Hans-CN")), "zh-CN");
        assert_eq!(pick(None, Some("pt-BR, fr;q=0.8")), "fr");
        assert_eq!(pick(None, None), "en");
    }

    #[test]
    fn patterns() {
        let c = cat("\"Delete {}?\" = \"刪除 {}？\"\n\"{} of {}\" = \"{2} 的 {1}\"\n\"Spaces\" = \"空間\"\n");
        let (p, t) = &c.patterns[0];
        assert_eq!(
            fill(
                t,
                &capture(p, "Delete fig?")
                    .map(|v| v.iter().map(|s| s.to_string()).collect::<Vec<_>>())
                    .unwrap_or_default()
            ),
            "刪除 fig？"
        );
        let (p, t) = &c.patterns[1];
        let caps: Vec<String> = capture(p, "3 of Spaces")
            .unwrap()
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(fill(t, &caps), "Spaces 的 3");
        assert!(capture(p, " of x").is_none());
    }

    #[test]
    fn pages() {
        // The real catalog: these are in it.
        let page = "<html><head><title>Spaces · blackthorn</title></head><body>\
            <nav><a href=\"/spaces\" class=\"on\">Spaces</a></nav>\
            <p class=\"hint\">Not   in the catalog <b>at all</b>.</p>\
            <input placeholder=\"Search\" value=\"Spaces\">\
            <pre>Spaces</pre><div translate=\"no\"><p>Spaces</p></div>\
            <script>var x = \"<p>Spaces</p>\";</script></body></html>";
        let out = html("zh-TW", page);
        assert!(
            out.contains("<a href=\"/spaces\" class=\"on\">空間</a>"),
            "{out}"
        );
        assert!(out.contains("<title>空間 · blackthorn</title>"), "{out}");
        assert!(out.contains("<pre>Spaces</pre>"));
        assert!(out.contains("<div translate=\"no\"><p>Spaces</p></div>"));
        assert!(out.contains("value=\"Spaces\""));
        assert!(out.contains("var x = \"<p>Spaces</p>\""));
        assert!(out.contains("Not   in the catalog <b>at all</b>."));
        assert_eq!(html("en", page), page);
        let m = missing("zh-TW", page);
        assert!(
            m.contains(&"Not in the catalog <b>at all</b>.".to_string()),
            "{m:?}"
        );
        assert!(!m.iter().any(|s| s == "at all"));
    }
}
