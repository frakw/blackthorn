//! Secrets (v0.19): the keys and passwords a space's programs use (an
//! email service's API key, a database password), kept by the hub and put
//! on the space's machines as files, so they never pass through a chat.
//!
//! - Values are sealed on the hub (/var/lib/blackthorn/secrets, root's):
//!   each version with a key of its own (ChaCha20-Poly1305), that key
//!   sealed with the hub's secrets key (/etc/blackthorn/secrets.key), both
//!   bound to the space, name and version.
//! - On a machine, a secret is /etc/blackthorn/secrets/<space key>/<name>,
//!   root's, readable by the space's own logins (group bt-<key>) alone.
//!   Its unit, if given, is restarted when it changes.
//! - The space's instructions name each secret, where it is and how to use
//!   it, never its value. Nothing reads a value back: it can only be
//!   replaced.
//! - Every minute, what the chats said and ran is searched for the values
//!   (the latest, and the one before for a day): a secret seen there is
//!   masked on the web, marked, logged and notified: replace it.

use crate::state::{Leak, Pending, SecretMeta, State};
use crate::{ctx, paths, sys};
use anyhow::{anyhow, bail, Context, Result};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use std::path::{Path, PathBuf};

pub const DIR: &str = "/var/lib/blackthorn/secrets";
pub const MASTER: &str = "/etc/blackthorn/secrets.key";
/// On a machine.
pub const REMOTE_DIR: &str = "/etc/blackthorn/secrets";

const MAGIC: &[u8] = b"btsecret1";
/// The largest value taken.
pub const MAX_VALUE: usize = 64 * 1024;
/// Shorter values are not looked for in chats (too many false finds).
const MIN_SCAN: usize = 8;
/// How long the value before stays looked for.
const PREVIOUS_SECS: u64 = 24 * 3600;

pub fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && !name.starts_with(['-', '.'])
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// A space key, as it goes into paths and scripts.
fn key_ok(key: &str) -> bool {
    !key.is_empty() && key.len() <= 32 && key.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Where a secret is on its machines.
pub fn remote_path(key: &str, name: &str) -> String {
    format!("{REMOTE_DIR}/{key}/{name}")
}

fn sealed_file(key: &str, name: &str, version: u32) -> PathBuf {
    Path::new(DIR).join(format!("{key}-{name}.v{version}"))
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("the kernel provides random numbers");
    b
}

fn aead(k: &[u8]) -> Result<LessSafeKey> {
    Ok(LessSafeKey::new(
        UnboundKey::new(&CHACHA20_POLY1305, k).map_err(|_| anyhow!("bad key"))?,
    ))
}

/// The hub's secrets key, made the first time.
fn master() -> Result<LessSafeKey> {
    let p = Path::new(MASTER);
    if !p.exists() {
        sys::mkdir(Path::new(paths::CONFIG_DIR), 0o755)?;
        let k = random::<32>();
        use base64::Engine as _;
        sys::write_file(
            p,
            &format!("{}\n", base64::engine::general_purpose::STANDARD.encode(k)),
            0o600,
            None,
        )?;
    }
    let text = std::fs::read_to_string(p).with_context(|| format!("reading {MASTER}"))?;
    use base64::Engine as _;
    let k = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .context("the secrets key is damaged")?;
    if k.len() != 32 {
        bail!("the secrets key is damaged");
    }
    aead(&k)
}

fn bound(key: &str, name: &str, version: u32) -> Vec<u8> {
    format!("blackthorn secret {key}/{name}/{version}").into_bytes()
}

/// Seals a value: MAGIC, nonce, its key sealed, nonce, the value sealed.
fn seal(key: &str, name: &str, version: u32, value: &[u8]) -> Result<Vec<u8>> {
    let ad = bound(key, name, version);
    let data_key = random::<32>();
    let mut wrapped = data_key.to_vec();
    let n1 = random::<12>();
    master()?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(n1),
            Aad::from(&ad),
            &mut wrapped,
        )
        .map_err(|_| anyhow!("sealing failed"))?;
    let mut body = value.to_vec();
    let n2 = random::<12>();
    aead(&data_key)?
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(n2), Aad::from(&ad), &mut body)
        .map_err(|_| anyhow!("sealing failed"))?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&n1);
    out.extend_from_slice(&wrapped);
    out.extend_from_slice(&n2);
    out.extend_from_slice(&body);
    Ok(out)
}

fn open(key: &str, name: &str, version: u32, sealed: &[u8]) -> Result<Vec<u8>> {
    let ad = bound(key, name, version);
    let rest = sealed.strip_prefix(MAGIC).context("not a sealed secret")?;
    if rest.len() < 12 + 48 + 12 + 16 {
        bail!("a sealed secret is cut short");
    }
    let (n1, rest) = rest.split_at(12);
    let (wrapped, rest) = rest.split_at(48);
    let (n2, body) = rest.split_at(12);
    let mut wk = wrapped.to_vec();
    let dk = master()?
        .open_in_place(
            Nonce::try_assume_unique_for_key(n1).map_err(|_| anyhow!("bad nonce"))?,
            Aad::from(&ad),
            &mut wk,
        )
        .map_err(|_| anyhow!("the secret {name} does not open (damaged, or moved)"))?
        .to_vec();
    let mut b = body.to_vec();
    let v = aead(&dk)?
        .open_in_place(
            Nonce::try_assume_unique_for_key(n2).map_err(|_| anyhow!("bad nonce"))?,
            Aad::from(&ad),
            &mut b,
        )
        .map_err(|_| anyhow!("the secret {name} does not open (damaged, or moved)"))?
        .to_vec();
    Ok(v)
}

/// A secret's value (root only; never shown: it goes to machines, and is
/// looked for in chats).
fn value(key: &str, name: &str, version: u32) -> Result<Vec<u8>> {
    let p = sealed_file(key, name, version);
    let sealed = std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?;
    open(key, name, version, &sealed)
}

/// What a secret is put on a machine with, run as root there.
/// A unit name as systemd takes it, which cannot pass for an option.
pub fn unit_ok(unit: &str) -> bool {
    unit.len() <= 100
        && !unit.starts_with('-')
        && unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@._:-\\".contains(&b))
}

/// The unit, if given, is restarted only where the space could restart it
/// itself: one of its own user, a system unit that runs as its login, or
/// any while it has root on the machine. Whoever may manage the space
/// cannot have root restart the machine's other services (sshd, Docker)
/// with every delivery.
pub fn deliver_script(key: &str, name: &str, value: &[u8], restart: &str) -> Result<String> {
    use base64::Engine as _;
    if !name_ok(name) || !key_ok(key) {
        bail!("an odd secret name");
    }
    if !restart.is_empty() && !unit_ok(restart) {
        bail!("an odd unit name");
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(value);
    Ok(format!(
        r#"#!/bin/sh
# blackthorn: the secret {name} of space {key}.
set -eu
k='{key}'
n='{name}'
u="bt-$k"
unit='{restart}'
id "$u" >/dev/null 2>&1 || {{ echo "space $k has no login here yet" >&2; exit 1; }}
mkdir -p {dir}
chown root:root {dir}
chmod 755 {dir}
d="{dir}/$k"
mkdir -p "$d"
chown root:"$u" "$d"
chmod 750 "$d"
umask 077
printf '%s' '{b64}' | base64 -d >"$d/.$n.tmp"
chown root:"$u" "$d/.$n.tmp"
chmod 640 "$d/.$n.tmp"
mv -f "$d/.$n.tmp" "$d/$n"
if [ -n "$unit" ] && [ -d /run/systemd/system ]; then
  if systemctl cat -- "$unit" >/dev/null 2>&1; then
    if [ "$(systemctl show -p User --value -- "$unit" 2>/dev/null)" = "$u" ] || grep -qs 'NOPASSWD: ALL' "/etc/sudoers.d/bt-$k-root"; then
      systemctl try-restart -- "$unit" && echo "bt: restarted $unit"
    else
      echo "bt: $unit not restarted: it does not run as $u, and the space has no root here"
    fi
  else
    systemctl --machine="$u@" --user try-restart -- "$unit" 2>/dev/null && echo "bt: restarted $unit (the space's)" || echo "bt: $unit not restarted"
  fi
fi
echo "bt: done"
"#,
        dir = REMOTE_DIR,
    ))
}

pub fn remove_script(key: &str, name: &str) -> Result<String> {
    if !name_ok(name) || !key_ok(key) {
        bail!("an odd secret name");
    }
    Ok(format!(
        r#"#!/bin/sh
# blackthorn: the secret {name} of space {key} is gone from here.
set -eu
d='{dir}/{key}'
rm -f "$d/{name}" "$d/.{name}.tmp"
rmdir "$d" 2>/dev/null || true
echo "bt: done"
"#,
        dir = REMOTE_DIR,
    ))
}

/// The script for a machine's pending secret work, or None when there is
/// nothing to do any more (the secret is gone, or it already has it).
pub fn pending_script(state: &State, host: &str, p: &Pending) -> Result<Option<(String, u32)>> {
    match p {
        Pending::Secret { key, name } => {
            let Some((_, s)) = state.space_by_key(key) else {
                return Ok(None);
            };
            let Some(m) = s.secrets.iter().find(|x| x.name == *name) else {
                return Ok(None);
            };
            if !m.hosts.iter().any(|h| h == host) {
                return Ok(None);
            }
            let v = value(key, name, m.version)?;
            Ok(Some((
                deliver_script(key, name, &v, &m.restart)?,
                m.version,
            )))
        }
        Pending::SecretRm { key, name } => Ok(Some((remove_script(key, name)?, 0))),
        _ => Ok(None),
    }
}

/// After a machine did its secret work: what it has now.
pub fn delivered(state: &mut State, host: &str, p: &Pending, version: u32) {
    if let Pending::Secret { key, name } = p {
        if let Some(s) = state.spaces.values_mut().find(|s| s.key == *key) {
            if let Some(m) = s.secrets.iter_mut().find(|x| x.name == *name) {
                m.delivered.insert(host.to_string(), version);
            }
        }
    }
}

/// What a secret is set with, besides its value.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Options {
    /// Machines to put it on (empty: every set-up machine of the space).
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub restart: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub remind_days: u32,
}

/// Sets a secret (a new one, or a new value for one): sealed here, then
/// put on its machines (now, or as soon as they can be reached). Returns
/// what happened on each machine.
pub fn set(space: &str, name: &str, value: &[u8], o: &Options, by: &str) -> Result<Vec<String>> {
    sys::require_root()?;
    if !name_ok(name) {
        bail!("a secret's name is lowercase letters, digits, - and _ (up to 40)");
    }
    if value.is_empty() || value.len() > MAX_VALUE {
        bail!("a secret is 1 byte to {} KB", MAX_VALUE / 1024);
    }
    if !o.restart.is_empty() && !unit_ok(&o.restart) {
        bail!("not a unit name: {}", o.restart);
    }
    if o.note.len() > 500 || o.url.len() > 300 || o.note.contains('\n') {
        bail!("the note or address is too long");
    }
    if !o.url.is_empty() && !o.url.starts_with("https://") {
        bail!("the address to replace it is an https:// one");
    }
    let mut ctx = ctx::Ctx::open()?;
    let now = ctx.now;
    let s = ctx.state.space(space)?.clone();
    let linux = |h: &str| {
        ctx.state
            .hosts
            .get(h)
            .is_some_and(|x| x.setup.is_some() && x.os == crate::state::Os::Linux)
    };
    let hosts: Vec<String> = if o.hosts.is_empty() {
        s.hosts()
            .into_iter()
            .filter(|h| linux(h))
            .map(String::from)
            .collect()
    } else {
        for h in &o.hosts {
            if !s.on(h) {
                bail!("{space} does not work on {h}");
            }
            if !linux(h.as_str()) {
                bail!("secrets go to set-up Linux machines; {h} is not one (thorn host setup {h})");
            }
        }
        o.hosts.clone()
    };
    if hosts.is_empty() {
        bail!("{space} works on no set-up Linux machine to put the secret on");
    }
    let old = s.secrets.iter().find(|x| x.name == name).cloned();
    let version = old.as_ref().map_or(1, |m| m.version + 1);
    sys::mkdir(Path::new(DIR), 0o700)?;
    let sealed = seal(&s.key, name, version, value)?;
    let file = sealed_file(&s.key, name, version);
    std::fs::write(&file, &sealed).with_context(|| format!("writing {}", file.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
    // The one before is kept (and looked for) a day; older ones go.
    if let Some(m) = &old {
        for v in 1..m.version {
            let _ = std::fs::remove_file(sealed_file(&s.key, name, v));
        }
    }
    let gone: Vec<String> = old
        .as_ref()
        .map(|m| {
            m.hosts
                .iter()
                .filter(|h| !hosts.contains(h))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let meta = SecretMeta {
        name: name.to_string(),
        hosts: hosts.clone(),
        restart: o.restart.trim().to_string(),
        url: o.url.trim().to_string(),
        note: o.note.trim().to_string(),
        remind_days: o.remind_days,
        version,
        set_at: now,
        delivered: old
            .as_ref()
            .map(|m| m.delivered.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|(h, _)| hosts.contains(h))
            .collect(),
        previous_until: if old.is_some() {
            now + PREVIOUS_SECS
        } else {
            0
        },
        leaked: None,
        reminded: 0,
    };
    let sp = ctx
        .state
        .spaces
        .get_mut(space)
        .context("the space went away")?;
    sp.secrets.retain(|x| x.name != name);
    sp.secrets.push(meta);
    sp.secrets.sort_by(|a, b| a.name.cmp(&b.name));
    let key = s.key.clone();
    for h in &hosts {
        queue(
            &mut ctx.state,
            h,
            Pending::Secret {
                key: key.clone(),
                name: name.into(),
            },
        );
    }
    for h in &gone {
        queue(
            &mut ctx.state,
            h,
            Pending::SecretRm {
                key: key.clone(),
                name: name.into(),
            },
        );
    }
    ctx.commit()?;
    drop(ctx);
    crate::activity::record(
        &key,
        "",
        by,
        "",
        &format!(
            "{} the secret {name} (version {version}) for {}",
            if old.is_some() { "replaced" } else { "added" },
            hosts.join(", ")
        ),
    )?;
    Ok(send_now(hosts.iter().chain(gone.iter())))
}

fn queue(state: &mut State, host: &str, p: Pending) {
    if let Some(h) = state.hosts.get_mut(host) {
        h.pending.retain(|q| q != &p);
        h.pending.push(p);
    }
}

/// Does the machines' pending work at once; what happened on each.
fn send_now<'a>(hosts: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut out = Vec::new();
    for h in hosts {
        match crate::logins::do_pending(h) {
            Ok(r) if r.is_empty() => out.push(format!("{h}: done")),
            Ok(r) => out.push(format!("{h}: done ({})", r.join("; "))),
            Err(e) => out.push(format!(
                "{h}: not reached yet, tried again every minute ({e:#})"
            )),
        }
    }
    out
}

/// Removes a secret: from the hub, and from its machines.
pub fn remove(space: &str, name: &str, by: &str) -> Result<Vec<String>> {
    sys::require_root()?;
    let mut ctx = ctx::Ctx::open()?;
    let s = ctx.state.space(space)?.clone();
    let Some(m) = s.secrets.iter().find(|x| x.name == name).cloned() else {
        bail!("{space} has no secret {name}");
    };
    if let Some(sp) = ctx.state.spaces.get_mut(space) {
        sp.secrets.retain(|x| x.name != name);
    }
    for h in &m.hosts {
        if let Some(x) = ctx.state.hosts.get_mut(h) {
            x.pending.retain(
                |p| !matches!(p, Pending::Secret { key, name: n } if *key == s.key && n == name),
            );
        }
        queue(
            &mut ctx.state,
            h,
            Pending::SecretRm {
                key: s.key.clone(),
                name: name.into(),
            },
        );
    }
    ctx.commit()?;
    drop(ctx);
    for v in 1..=m.version {
        let _ = std::fs::remove_file(sealed_file(&s.key, name, v));
    }
    crate::activity::record(&s.key, "", by, "", &format!("removed the secret {name}"))?;
    Ok(send_now(m.hosts.iter()))
}

/// Forgets a removed space's secrets on the hub (its machines lose them
/// with its logins).
pub fn forget(key: &str) {
    if let Ok(dir) = std::fs::read_dir(DIR) {
        let prefix = format!("{key}-");
        for e in dir.flatten() {
            if e.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// A secret as listed: never its value.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct View {
    pub space: String,
    pub meta: SecretMeta,
    pub path: String,
    /// Time to replace it (its reminder is due).
    pub due: bool,
    /// Machines that do not have the latest version yet.
    pub waiting: Vec<String>,
}

pub fn list(state: &State, space: Option<&str>, now: u64) -> Vec<View> {
    let mut out = Vec::new();
    for (n, s) in &state.spaces {
        if space.is_some_and(|w| w != n) {
            continue;
        }
        for m in &s.secrets {
            out.push(View {
                space: n.clone(),
                path: remote_path(&s.key, &m.name),
                due: m.remind_days > 0 && now >= m.set_at + u64::from(m.remind_days) * 86400,
                waiting: m
                    .hosts
                    .iter()
                    .filter(|h| m.delivered.get(*h) != Some(&m.version))
                    .cloned()
                    .collect(),
                meta: m.clone(),
            });
        }
    }
    out
}

/// The values looked for: (space key, space, name, the forms it may take
/// in a transcript or on a page).
pub struct Scanner {
    items: Vec<(String, String, String, Vec<String>)>,
}

impl Scanner {
    pub fn load(state: &State, now: u64) -> Scanner {
        let mut items = Vec::new();
        for (sn, s) in &state.spaces {
            for m in &s.secrets {
                let mut versions = vec![m.version];
                if m.previous_until > now && m.version > 1 {
                    versions.push(m.version - 1);
                }
                let mut forms = Vec::new();
                for v in versions {
                    let Ok(val) = value(&s.key, &m.name, v) else {
                        continue;
                    };
                    let Ok(text) = String::from_utf8(val) else {
                        continue;
                    };
                    let text = text.trim().to_string();
                    if text.len() < MIN_SCAN {
                        continue;
                    }
                    // As it is, and as JSON writes it (transcripts).
                    let json = serde_json::to_string(&text).unwrap_or_default();
                    let json = json.trim_matches('"').to_string();
                    if json != text {
                        forms.push(json);
                    }
                    forms.push(text);
                }
                if !forms.is_empty() {
                    items.push((s.key.clone(), sn.clone(), m.name.clone(), forms));
                }
            }
        }
        Scanner { items }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The secrets a text holds: (space key, space, name).
    pub fn find(&self, text: &str) -> Vec<(String, String, String)> {
        self.items
            .iter()
            .filter(|(_, _, _, forms)| forms.iter().any(|f| text.contains(f.as_str())))
            .map(|(k, s, n, _)| (k.clone(), s.clone(), n.clone()))
            .collect()
    }

    /// Replaces every value in a text with [secret: name].
    pub fn mask(&self, text: &str) -> String {
        let mut t = text.to_string();
        for (_, _, n, forms) in &self.items {
            for f in forms {
                if t.contains(f.as_str()) {
                    t = t.replace(f.as_str(), &format!("[secret: {n}]"));
                }
            }
        }
        t
    }

    /// The same through every string of a JSON value.
    pub fn mask_json(&self, v: &mut serde_json::Value) {
        match v {
            serde_json::Value::String(s) => {
                if self
                    .items
                    .iter()
                    .any(|(_, _, _, forms)| forms.iter().any(|f| s.contains(f.as_str())))
                {
                    *s = self.mask(s);
                }
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(|x| self.mask_json(x)),
            serde_json::Value::Object(o) => o.values_mut().for_each(|x| self.mask_json(x)),
            _ => {}
        }
    }
}

/// A text with every secret's value masked, for what leaves the hub.
pub fn mask_text(text: &str) -> String {
    match ctx::read_only() {
        Ok((_, state)) if state.spaces.values().any(|s| !s.secrets.is_empty()) => {
            Scanner::load(&state, crate::state::now()).mask(text)
        }
        _ => text.to_string(),
    }
}

/// Masks the secrets in what the API is about to send.
pub fn mask_reply(v: &mut serde_json::Value) {
    let Ok((_, state)) = ctx::read_only() else {
        return;
    };
    let any = state.spaces.values().any(|s| !s.secrets.is_empty());
    if any {
        Scanner::load(&state, crate::state::now()).mask_json(v);
    }
}

/// Called by the activity tick with what a chat wrote since: notes the
/// secrets seen there.
pub fn seen(found: &[(String, String, String)], space: &str, chat: &str) {
    if found.is_empty() {
        return;
    }
    let place = format!("chat {chat} of space {space}");
    let Ok(mut ctx) = ctx::Ctx::open() else {
        return;
    };
    let now = ctx.now;
    let mut new = Vec::new();
    for (key, owner, name) in found {
        if let Some(m) = ctx
            .state
            .spaces
            .get_mut(owner)
            .and_then(|s| s.secrets.iter_mut().find(|m| m.name == *name))
        {
            m.leaked = Some(Leak {
                at: now,
                place: place.clone(),
            });
            new.push((key.clone(), owner.clone(), name.clone(), m.url.clone()));
        }
    }
    if ctx.commit().is_err() {
        return;
    }
    drop(ctx);
    let n = crate::notify::Notify::load();
    for (key, owner, name, url) in new {
        let _ = crate::activity::record(
            &key,
            chat,
            "",
            "",
            &format!("the secret {name} appeared in {place}: replace it"),
        );
        if n.on() {
            let _ = crate::notify::send(
                &n,
                &format!("Secret {name} of {owner} seen in a chat"),
                &format!(
                    "It appeared in {place}, so it reached the AI provider. Replace it{}, then set the new one in blackthorn.",
                    if url.is_empty() {
                        String::new()
                    } else {
                        format!(" ({url})")
                    }
                ),
                "warning",
            );
        }
    }
}

/// Every minute: reminders to replace secrets, and the value before
/// dropped after its day.
pub fn tick() {
    let Ok(mut ctx) = ctx::Ctx::open() else {
        return;
    };
    let now = ctx.now;
    let mut due = Vec::new();
    let mut changed = false;
    for (sn, s) in ctx.state.spaces.iter_mut() {
        for m in s.secrets.iter_mut() {
            if m.previous_until != 0 && m.previous_until <= now {
                m.previous_until = 0;
                if m.version > 1 {
                    let _ = std::fs::remove_file(sealed_file(&s.key, &m.name, m.version - 1));
                }
                changed = true;
            }
            let at = m.set_at + u64::from(m.remind_days) * 86400;
            if m.remind_days > 0 && now >= at && m.reminded < at {
                m.reminded = now;
                due.push((sn.clone(), m.name.clone(), m.url.clone()));
                changed = true;
            }
        }
    }
    if changed {
        let _ = ctx.commit();
    }
    drop(ctx);
    let n = crate::notify::Notify::load();
    if n.on() {
        for (space, name, url) in due {
            let _ = crate::notify::send(
                &n,
                &format!("Time to replace the secret {name} of {space}"),
                &format!(
                    "Make a new one{}, set it in blackthorn, then delete the old one there.",
                    if url.is_empty() {
                        String::new()
                    } else {
                        format!(" ({url})")
                    }
                ),
                "key",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_scripts() {
        assert!(name_ok("resend"));
        assert!(name_ok("db_password-2"));
        assert!(!name_ok("Resend"));
        assert!(!name_ok("../x"));
        assert!(!name_ok("-x"));
        let s = deliver_script("a1b2c3d4", "resend", b"re_123'\n", "shop.service").unwrap();
        assert!(s.contains("printf '%s' 'cmVfMTIzJwo=' | base64 -d"));
        assert!(s.contains("chmod 640"));
        assert!(!s.contains("re_123"), "the value only as base64");
        assert!(deliver_script("a1b2c3d4", "x", b"v", "a'b").is_err());
        assert!(deliver_script("a1b2c3d4", "x", b"v", "--host=x").is_err());
        assert!(
            unit_ok("shop.service") && unit_ok("app@1.service") && unit_ok("dev-sda\\x2d1.mount")
        );
        assert!(!unit_ok("-x") && !unit_ok("a b") && !unit_ok("a;b") && !unit_ok("a$b"));
        assert!(
            s.contains("systemctl show -p User --value -- \"$unit\" 2>/dev/null)\" = \"$u\" ]"),
            "a system unit is restarted only if it runs as the space"
        );
        assert!(remove_script("a1b2c3d4", "resend")
            .unwrap()
            .contains("rm -f \"$d/resend\""));
    }

    #[test]
    fn masking() {
        let sc = Scanner {
            items: vec![(
                "k".into(),
                "shop".into(),
                "resend".into(),
                vec!["re_abcdefgh123".into()],
            )],
        };
        assert_eq!(sc.mask("key=re_abcdefgh123 ok"), "key=[secret: resend] ok");
        assert_eq!(sc.find("x re_abcdefgh123").len(), 1);
        assert!(sc.find("nothing").is_empty());
        let mut v = serde_json::json!({"a": ["re_abcdefgh123"], "b": 1});
        sc.mask_json(&mut v);
        assert_eq!(v["a"][0], "[secret: resend]");
    }
}
