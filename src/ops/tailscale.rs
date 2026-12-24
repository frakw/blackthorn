//! Tailscale on the hub, and the tailnet's machines.

use super::*;

/// Installs Tailscale, or signs the hub in, started from the hub.
pub const TAILSCALE_UNIT: &str = "blackthorn-tailscale.service";
/// Tailscale's own web interface (`tailscale set --webclient`), on the
/// hub's tailnet addresses.
pub const TAILSCALE_WEB_PORT: u16 = 5252;
pub(super) const TAILSCALE_INSTALLER: &str = "https://tailscale.com/install.sh";

/// Tailscale on the hub, for the web UI.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TailscaleView {
    pub installed: bool,
    pub version: Option<String>,
    /// tailscaled's state: "Running", "NeedsLogin", "Stopped", "Starting",
    /// "NeedsMachineAuth", "NoState"; empty if it does not answer.
    pub state: String,
    /// Where to sign in, while it waits for that.
    pub auth_url: Option<String>,
    /// The hub's name on the tailnet.
    pub name: Option<String>,
    pub ips: Vec<IpAddr>,
    pub tailnet: Option<String>,
    /// "Tailscale", or the host name of your own coordination server.
    pub control: Option<String>,
    pub peers: usize,
    pub online: usize,
    /// Its web interface is on.
    pub web_client: bool,
    /// What blackthorn started for it and is still running.
    pub busy: Option<String>,
    /// The last lines that wrote.
    pub log: Vec<String>,
}

impl TailscaleView {
    /// Tailscale's web interface, if it is on: on the hub's first tailnet
    /// address.
    pub fn web_url(&self) -> Option<String> {
        if !self.web_client {
            return None;
        }
        let ip = self.ips.iter().find(|i| i.is_ipv4()).or(self.ips.first())?;
        Some(match ip {
            IpAddr::V4(v) => format!("http://{v}:{TAILSCALE_WEB_PORT}/"),
            IpAddr::V6(v) => format!("http://[{v}]:{TAILSCALE_WEB_PORT}/"),
        })
    }

    /// The admin console, with Tailscale's own coordination server.
    pub fn console_url(&self) -> Option<&'static str> {
        (self.control.as_deref() == Some("Tailscale"))
            .then_some("https://login.tailscale.com/admin/machines")
    }
}

pub fn tailscale_view() -> TailscaleView {
    let version = sys::output("tailscale", &["version"])
        .ok()
        .and_then(|v| v.lines().next().map(|l| l.trim().to_string()));
    let mut v = TailscaleView {
        installed: version.is_some(),
        version,
        ..Default::default()
    };
    let unit = sys::unit_state(TAILSCALE_UNIT);
    if matches!(unit.as_str(), "active" | "activating") {
        v.busy = sys::output(
            "systemctl",
            &["show", "--property=Description", "--value", TAILSCALE_UNIT],
        )
        .ok()
        .map(|d| d.trim().trim_start_matches("blackthorn: ").to_string());
    }
    v.log = sys::output(
        "journalctl",
        &[
            "--unit",
            TAILSCALE_UNIT,
            "--lines",
            "8",
            "--no-pager",
            "--output",
            "cat",
            "--since",
            "-1h",
        ],
    )
    .map(|o| o.lines().map(String::from).collect())
    .unwrap_or_default();
    if !v.installed {
        return v;
    }
    if let Ok(out) = sys::output("tailscale", &["status", "--json"]) {
        read_tailscale_status(&mut v, &out);
    }
    if let Ok(prefs) = sys::output("tailscale", &["debug", "prefs"]) {
        v.control = control_name(&prefs);
        v.web_client = web_client_on(&prefs);
    }
    v
}

pub(super) fn web_client_on(prefs: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(prefs)
        .ok()
        .and_then(|p| p["RunWebClient"].as_bool())
        .unwrap_or(false)
}

/// Whether Tailscale's web interface is on (false without Tailscale). The
/// firewall closes its port otherwise.
pub fn tailscale_web_client() -> bool {
    sys::output("tailscale", &["debug", "prefs"]).is_ok_and(|p| web_client_on(&p))
}

/// Fills in what `tailscale status --json` says.
pub(super) fn read_tailscale_status(v: &mut TailscaleView, json: &str) {
    let Ok(j) = serde_json::from_str::<serde_json::Value>(json) else {
        return;
    };
    let text = |x: &serde_json::Value| x.as_str().filter(|s| !s.is_empty()).map(String::from);
    v.state = text(&j["BackendState"]).unwrap_or_default();
    v.auth_url = text(&j["AuthURL"]);
    v.name = text(&j["Self"]["DNSName"]).map(|n| n.trim_end_matches('.').to_string());
    v.ips = j["Self"]["TailscaleIPs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i.as_str()?.parse().ok())
        .collect();
    v.tailnet = text(&j["CurrentTailnet"]["Name"]);
    if let Some(peers) = j["Peer"].as_object() {
        v.peers = peers.len();
        v.online = peers
            .values()
            .filter(|p| p["Online"].as_bool() == Some(true))
            .count();
    }
}

/// Runs a script for Tailscale in its own unit, so it outlives the
/// request and its output can be shown.
pub(super) fn tailscale_job(what: &str, script: &str) -> Result<()> {
    if matches!(
        sys::unit_state(TAILSCALE_UNIT).as_str(),
        "active" | "activating"
    ) {
        bail!("blackthorn is already working on Tailscale (journalctl -u {TAILSCALE_UNIT})");
    }
    // A finished run of the unit is cleared first.
    let _ = sys::systemctl(&["reset-failed", TAILSCALE_UNIT]);
    sys::run(
        "systemd-run",
        &[
            "--unit",
            TAILSCALE_UNIT,
            "--collect",
            "--quiet",
            "--description",
            &format!("blackthorn: {what}"),
            "/bin/sh",
            "-c",
            script,
        ],
    )
}

/// Installs Tailscale with its own installer (its package repository, for
/// this system), and starts it.
pub fn tailscale_install() -> Result<String> {
    sys::require_root()?;
    if tailscale_view().installed {
        bail!("Tailscale is installed already");
    }
    tailscale_job(
        "installing Tailscale",
        &format!(
            "set -e; f=$(mktemp); trap 'rm -f \"$f\"' EXIT; \
             curl -fsSL --proto '=https' -o \"$f\" {TAILSCALE_INSTALLER}; sh \"$f\" </dev/null; \
             systemctl enable --now tailscaled; echo 'Tailscale is installed: sign in next.'"
        ),
    )?;
    Ok("installing Tailscale".into())
}

/// Signs the hub in to Tailscale (its own coordination server): the sign-in
/// link shows on the Settings page. The hub keeps its own DNS settings.
pub fn tailscale_up() -> Result<String> {
    sys::require_root()?;
    let v = tailscale_view();
    if !v.installed {
        bail!("Tailscale is not installed");
    }
    if v.state == "Running" {
        bail!("the hub is on a tailnet already");
    }
    tailscale_job(
        "signing in to Tailscale",
        "tailscale up --accept-dns=false && echo 'Signed in: the hub is on the tailnet.'",
    )?;
    Ok("signing in: the sign-in link shows here in a moment".into())
}

/// Turns Tailscale's web interface on or off. Only the addresses allowed to
/// manage the hub reach it (inbound.admin_from).
pub fn tailscale_web(on: bool) -> Result<String> {
    sys::require_root()?;
    if !tailscale_view().installed {
        bail!("Tailscale is not installed");
    }
    sys::run("tailscale", &["set", &format!("--webclient={on}")])?;
    // Its port opens and closes with it, in the hub's firewall too.
    let (cfg, state) = ctx::read_only()?;
    crate::apply::firewall_rules(&cfg, &state, crate::state::now(), true)?;
    Ok(if on {
        format!("Tailscale's web interface is on, at port {TAILSCALE_WEB_PORT} of the hub's tailnet address")
    } else {
        "Tailscale's web interface is off".into()
    })
}

// ---------------------------------------------------------------- tailnet

/// A device on the hub's tailnet, from `tailscale status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Peer {
    pub name: String,
    pub ips: Vec<IpAddr>,
    pub online: bool,
    pub os: String,
    /// The hub itself.
    pub hub: bool,
}

pub fn tailnet_peers() -> Vec<Peer> {
    let Ok(out) = Command::new("tailscale")
        .args(["status", "--json"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_tailscale_status(&String::from_utf8_lossy(&out.stdout))
}

pub(super) fn parse_tailscale_status(s: &str) -> Vec<Peer> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(s) else {
        return Vec::new();
    };
    let peer = |p: &serde_json::Value, hub: bool| -> Option<Peer> {
        let name = p["HostName"]
            .as_str()
            .filter(|n| !n.is_empty())
            .or_else(|| p["DNSName"].as_str()?.split('.').next())?
            .to_string();
        let ips: Vec<IpAddr> = p["TailscaleIPs"]
            .as_array()?
            .iter()
            .filter_map(|x| x.as_str()?.parse().ok())
            .collect();
        Some(Peer {
            name,
            ips,
            online: hub || p["Online"].as_bool().unwrap_or(false),
            os: p["OS"].as_str().unwrap_or("").to_string(),
            hub,
        })
    };
    let mut out: Vec<Peer> = v["Peer"]
        .as_object()
        .map(|m| m.values().filter_map(|p| peer(p, false)).collect())
        .unwrap_or_default();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(me) = peer(&v["Self"], true) {
        out.insert(0, me);
    }
    out
}
