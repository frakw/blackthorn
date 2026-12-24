//! Codex's own Remote Control: reaching a space's Codex from the Codex app
//! (Settings > Connections), on devices paired with a code from the hub.
//! Asked of the space's Codex through its bridge (see bridge.rs).

use crate::bridge::*;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Remote Control as the space's Codex says: whether it is on, connected,
/// and the name the Codex app lists it under.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Remote {
    pub on: bool,
    /// "disabled", "connecting", "connected" or "errored".
    pub status: String,
    pub name: String,
    /// The pairing code last asked for, while it works.
    #[serde(default)]
    pub pairing: Option<Pairing>,
}

/// A code to pair a device with, and until when it works.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Pairing {
    pub code: String,
    pub expires: i64,
    /// How many devices were paired when it was asked for.
    #[serde(default)]
    pub before: usize,
}

/// A device paired with a space's Codex.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Its kind and system ("iOS 26.1", "macOS 15.4").
    pub what: String,
    /// When it was last seen, in seconds since 1970; 0 if never.
    pub seen: u64,
}

pub fn remote(at: At) -> Result<Remote> {
    let s = space(at)?;
    let v = call(&s.run.key, json!({"op": "remote", "what": "status"}), QUICK)?;
    Ok(Remote {
        on: v["on"].as_bool().unwrap_or(false),
        status: clip(v["status"].as_str().unwrap_or(""), 20),
        name: clip(v["name"].as_str().unwrap_or(""), 100),
        pairing: pairing_of(&v["pairing"]),
    })
}

/// A pairing code as the bridge gave it, if it looks like one.
fn pairing_of(v: &Value) -> Option<Pairing> {
    let code = v["code"].as_str().unwrap_or("");
    if code.is_empty()
        || code.len() > 40
        || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    Some(Pairing {
        code: code.to_string(),
        expires: v["expires"].as_i64().unwrap_or(0),
        before: v["before"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0),
    })
}

/// A short-lived code that pairs a device's Codex app with the space.
pub fn pair(at: At, by: &str) -> Result<Pairing> {
    let s = space(at)?;
    let v = call(&s.run.key, json!({"op": "remote", "what": "pair"}), QUICK)?;
    let Some(p) = pairing_of(&v) else {
        bail!("Codex gave no pairing code");
    };
    crate::activity::record(
        &s.key,
        "",
        by,
        "",
        "asked for a code to pair a device with the Codex app",
    )?;
    Ok(p)
}

pub fn devices(at: At) -> Result<Vec<Device>> {
    let s = space(at)?;
    let v = call(
        &s.run.key,
        json!({"op": "remote", "what": "devices"}),
        QUICK,
    )?;
    let text = |x: &Value| clip(x.as_str().unwrap_or(""), 80);
    Ok(v.as_array()
        .map(|a| {
            a.iter()
                .take(50)
                .map(|d| {
                    let what: Vec<String> = [&d["platform"], &d["osVersion"], &d["deviceModel"]]
                        .iter()
                        .map(|x| text(x))
                        .filter(|x| !x.is_empty())
                        .collect();
                    let id = text(&d["clientId"]);
                    Device {
                        name: match text(&d["displayName"]) {
                            n if n.is_empty() => id.chars().take(12).collect(),
                            n => n,
                        },
                        id,
                        what: what.join(" "),
                        seen: d["lastSeenAt"]
                            .as_i64()
                            .map(|t| if t > 100_000_000_000 { t / 1000 } else { t })
                            .and_then(|t| u64::try_from(t).ok())
                            .unwrap_or(0),
                    }
                })
                .filter(|d| !d.id.is_empty())
                .collect()
        })
        .unwrap_or_default())
}

/// Removes a paired device: it can no longer reach the space.
pub fn unpair(at: At, device: &str, by: &str) -> Result<()> {
    if device.is_empty()
        || device.len() > 200
        || !device
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
    {
        bail!("no such device: {device}");
    }
    let s = space(at)?;
    call(
        &s.run.key,
        json!({"op": "remote", "what": "unpair", "client": device}),
        QUICK,
    )?;
    crate::activity::record(
        &s.key,
        "",
        by,
        "",
        &format!("removed device {device} from the Codex app"),
    )?;
    Ok(())
}
