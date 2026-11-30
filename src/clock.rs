//! The machines' clocks against the hub's.
//!
//! Certificates last ten minutes, so a machine whose clock is off by more
//! than a few refuses each new one as expired (or not yet valid), and its
//! spaces cannot log in. Every hour (every ten minutes while one is off)
//! the tick asks each Linux or macOS machine the time over the management
//! login. Certificates for a machine are then signed for a window moved by
//! its offset (up to an hour; see ca.rs), and an offset of more than a
//! minute is shown as a problem to fix on that machine.
//!
//! Results go to /var/lib/blackthorn/clock.json.

use crate::paths;
use crate::state::{now, Host, Os, State};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// An offset worth telling about, in seconds.
pub const WARN: i64 = 60;
/// The most a certificate's window is moved by.
pub const MAX_FIX: i64 = 3600;
/// How often a machine is asked, and how often while its clock is off.
const EVERY: u64 = 3600;
const EVERY_OFF: u64 = 600;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct Clock {
    /// When it was asked, Unix seconds (the hub's).
    pub at: u64,
    /// Its clock minus the hub's, in seconds.
    pub offset: i64,
    /// When asking it last failed (it could not be logged in to, say), if
    /// after `at`: it is asked again an hour later, not every minute.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tried: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// The last results, by machine.
pub fn load() -> BTreeMap<String, Clock> {
    std::fs::read(paths::CLOCK_FILE)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(c: &BTreeMap<String, Clock>) -> Result<()> {
    // Root's alone, as reach.json: it names every machine.
    crate::sys::write_file(
        std::path::Path::new(paths::CLOCK_FILE),
        &serde_json::to_string(c)?,
        0o600,
        None,
    )
}

/// A machine's offset as last measured, if it is one to trust: no older
/// than a day.
pub fn offset(name: &str) -> Option<i64> {
    offset_in(&load(), name, now())
}

pub fn offset_in(all: &BTreeMap<String, Clock>, name: &str, now: u64) -> Option<i64> {
    all.get(name)
        .filter(|c| c.at > 0 && now.saturating_sub(c.at) <= 24 * 3600)
        .map(|c| c.offset)
}

/// How far a certificate's window must reach before and after the hub's
/// own for machines with these offsets: (seconds earlier, seconds later),
/// each at most `MAX_FIX`.
pub fn window(offsets: impl IntoIterator<Item = i64>) -> (u64, u64) {
    let mut early = 0i64;
    let mut late = 0i64;
    for o in offsets {
        // A clock off by seconds needs nothing: certificates start five
        // minutes back, and are renewed with minutes left.
        if o.abs() <= WARN {
            continue;
        }
        let o = o.clamp(-MAX_FIX, MAX_FIX);
        early = early.max(-o);
        late = late.max(o);
    }
    (early as u64, late as u64)
}

/// "3 min ahead of the hub's", "40 s behind the hub's".
pub fn describe(offset: i64) -> String {
    let n = offset.unsigned_abs();
    let amount = if n >= 90 {
        format!("{} min", (n + 30) / 60)
    } else {
        format!("{n} s")
    };
    format!(
        "{amount} {} the hub's",
        if offset > 0 { "ahead of" } else { "behind" }
    )
}

/// What to say about a machine whose clock is off; None when it keeps
/// time.
pub fn problem(offset: Option<i64>) -> Option<String> {
    let o = offset?;
    if o.abs() <= WARN {
        return None;
    }
    Some(format!(
        "its clock is {}: set it to keep time (on Linux: sudo timedatectl set-ntp true). \
         blackthorn's certificates make up for {} for now",
        describe(o),
        if o.abs() <= MAX_FIX {
            "it"
        } else {
            "an hour of it; its spaces cannot log in until it is fixed"
        }
    ))
}

/// Whether blackthorn can ask this machine the time.
fn askable(h: &Host) -> bool {
    matches!(h.os, Os::Linux | Os::Macos)
}

/// Asks a machine the time over the management login: its clock minus
/// the hub's.
pub fn measure(name: &str, h: &Host) -> Result<i64> {
    if !askable(h) {
        bail!("{name} runs {}; its clock is not checked", h.os);
    }
    let ask = |cert: Option<&std::path::Path>| -> Result<(std::process::Output, f64, f64)> {
        let before = unix_f64();
        let out = match cert {
            Some(c) => crate::remote::ssh_with(
                name,
                h,
                &paths::key_file(name),
                Some(c),
                &h.user,
                "date +%s",
                None,
            )?,
            None => crate::remote::ssh(name, h, &paths::key_file(name), &h.user, "date +%s", None)?,
        };
        Ok((out, before, unix_f64()))
    };
    let (mut out, mut before, mut after) = ask(None)?;
    // Only a certificate logs in there, and the usual one was refused:
    // the clock may be too far off for it. Ask with one valid for longer.
    if out.status.code() == Some(255) && h.ca && h.key_dropped {
        if let Ok(c) = crate::ca::wide_manage_cert(name, h) {
            (out, before, after) = ask(Some(&c))?;
            let _ = std::fs::remove_file(&c);
        }
    }
    if !out.status.success() {
        bail!(
            "could not ask {name} the time: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let theirs: i64 = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("{name} answered the time with something else"))?;
    // Their clock was read about halfway through the connection.
    let ours = ((before + after) / 2.0).round() as i64;
    Ok(theirs - ours)
}

fn unix_f64() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Records one machine's offset (after `thorn host check`).
pub fn record(name: &str, offset: i64) {
    let mut all = load();
    all.insert(
        name.to_string(),
        Clock {
            at: now(),
            offset,
            tried: 0,
        },
    );
    if let Err(e) = save(&all) {
        eprintln!("clock: {e:#}");
    }
}

/// Whether a machine is due to be asked.
fn due(c: Option<&Clock>, now: u64) -> bool {
    match c {
        None => true,
        // It failed last: an hour later (not every minute, which would
        // fill its log with failed logins).
        Some(c) if c.tried > c.at => now.saturating_sub(c.tried) >= EVERY,
        Some(c) => {
            let every = if c.offset.abs() > WARN {
                EVERY_OFF
            } else {
                EVERY
            };
            now.saturating_sub(c.at) >= every
        }
    }
}

/// Every minute: asks the machines that are due, at the same time.
pub fn tick(state: &State) {
    let t = now();
    let mut all = load();
    // Machines that are gone.
    all.retain(|n, _| state.hosts.contains_key(n));
    let reach = crate::reach::load();
    let asks: Vec<_> = state
        .hosts
        .iter()
        .filter(|(n, h)| {
            askable(h)
                && !h.blocked(t)
                && due(all.get(*n), t)
                && reach.get(*n).map_or(true, |r| r.ok)
        })
        .map(|(n, h)| {
            let (n, h) = (n.clone(), h.clone());
            (n.clone(), std::thread::spawn(move || measure(&n, &h)))
        })
        .collect();
    for (name, j) in asks {
        match j.join() {
            Ok(Ok(offset)) => {
                let before = all.get(&name).map(|c| c.offset);
                if offset.abs() > WARN && before.map_or(true, |b| b.abs() <= WARN) {
                    println!("{name}: its clock is {}", describe(offset));
                }
                all.insert(
                    name,
                    Clock {
                        at: t,
                        offset,
                        tried: 0,
                    },
                );
            }
            Ok(Err(e)) => {
                eprintln!("clock: {e:#}");
                all.entry(name).or_default().tried = t;
            }
            Err(_) => {
                eprintln!("clock: asking {name} failed");
                all.entry(name).or_default().tried = t;
            }
        }
    }
    if let Err(e) = save(&all) {
        eprintln!("clock: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_reach_as_far_as_the_offsets() {
        assert_eq!(window([]), (0, 0));
        assert_eq!(window([900]), (0, 900));
        assert_eq!(window([-120, 90]), (120, 90));
        assert_eq!(window([1, -2, 60]), (0, 0), "seconds off need nothing");
        assert_eq!(window([10_000, -10_000]), (3600, 3600));
    }

    #[test]
    fn says_how_far_off() {
        assert_eq!(describe(900), "15 min ahead of the hub's");
        assert_eq!(describe(-40), "40 s behind the hub's");
        assert_eq!(problem(Some(30)), None);
        assert_eq!(problem(None), None);
        assert!(problem(Some(-900)).unwrap().contains("15 min behind"));
        assert!(problem(Some(7200)).unwrap().contains("cannot log in"));
    }

    #[test]
    fn asks_more_often_while_off() {
        let ok = Clock {
            at: 1000,
            offset: 2,
            tried: 0,
        };
        let off = Clock {
            at: 1000,
            offset: 900,
            tried: 0,
        };
        assert!(due(None, 1000));
        assert!(!due(Some(&ok), 1000 + 700));
        assert!(due(Some(&off), 1000 + 700));
        assert!(due(Some(&ok), 1000 + 3600));
        // Failing: an hour later, not each minute.
        let failing = Clock {
            at: 0,
            offset: 0,
            tried: 5000,
        };
        assert!(!due(Some(&failing), 5000 + 60));
        assert!(!due(Some(&failing), 5000 + 700));
        assert!(due(Some(&failing), 5000 + 3600));
        let mut all = BTreeMap::new();
        all.insert("f".to_string(), failing);
        assert_eq!(offset_in(&all, "f", 5000), None, "no offset was measured");
    }

    #[test]
    fn old_results_are_not_trusted() {
        let mut all = BTreeMap::new();
        all.insert(
            "a".to_string(),
            Clock {
                at: 1000,
                offset: 900,
                tried: 0,
            },
        );
        assert_eq!(offset_in(&all, "a", 2000), Some(900));
        assert_eq!(offset_in(&all, "a", 1000 + 25 * 3600), None);
        assert_eq!(offset_in(&all, "b", 2000), None);
    }
}
