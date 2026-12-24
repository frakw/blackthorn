//! Updating blackthorn itself.

use super::*;

pub const RELEASES: &str = "https://github.com/frakw/blackthorn/releases";
pub const UPDATE_UNIT: &str = "blackthorn-update.service";

/// An update is running. Its unit is transient (systemd-run): once it is
/// done its file is gone, and asking systemctl about it by name then logs
/// "Failed to open /run/systemd/transient/..." every time (the web UI asks
/// often), so it is asked about only while its file is there.
pub fn update_running() -> bool {
    Path::new("/run/systemd/transient")
        .join(UPDATE_UNIT)
        .exists()
        && matches!(
            sys::unit_state(UPDATE_UNIT).as_str(),
            "active" | "activating"
        )
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: Option<String>,
    pub newer: bool,
    /// The release page of `latest`.
    pub url: Option<String>,
    pub error: Option<String>,
    /// An update is running right now.
    pub running: bool,
}

/// "v0.4.1" -> (0, 4, 1). Pre-releases and anything else: None.
pub fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut it = v.trim().strip_prefix('v').unwrap_or(v.trim()).split('.');
    let mut n = || -> Option<u64> {
        let p = it.next()?;
        (!p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            .then(|| p.parse().ok())
            .flatten()
    };
    let v = (n()?, n()?, n()?);
    it.next().is_none().then_some(v)
}

/// The tag GitHub redirects releases/latest to.
pub(super) fn parse_release_tag(redirect: &str) -> Option<String> {
    let tag = redirect.trim().rsplit_once("/releases/tag/")?.1;
    (tag.starts_with('v') && parse_version(tag).is_some()).then(|| tag.to_string())
}

pub fn latest_release() -> Result<String> {
    let out = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "15",
            "--proto",
            "=https",
            "-o",
            "/dev/null",
            "-w",
            "%{redirect_url}",
            &format!("{RELEASES}/latest"),
        ])
        .output()
        .context("running curl")?;
    if !out.status.success() {
        bail!(
            "could not reach GitHub: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parse_release_tag(&String::from_utf8_lossy(&out.stdout))
        .context("GitHub did not name a latest release")
}

pub fn update_check() -> UpdateInfo {
    let current = env!("CARGO_PKG_VERSION").to_string();
    let running = update_running();
    match latest_release() {
        Ok(tag) => UpdateInfo {
            newer: parse_version(&tag) > parse_version(&current),
            url: Some(format!("{RELEASES}/tag/{tag}")),
            latest: Some(tag),
            current,
            error: None,
            running,
        },
        Err(e) => UpdateInfo {
            current,
            error: Some(format!("{e:#}")),
            running,
            ..Default::default()
        },
    }
}

/// Starts the installer of the latest release in its own systemd unit (it
/// restarts the API and the web UI as it goes). Returns the tag.
pub fn update_start() -> Result<String> {
    sys::require_root()?;
    let info = update_check();
    if info.running {
        bail!("an update is already running (journalctl -u {UPDATE_UNIT})");
    }
    if let Some(e) = info.error {
        bail!(e);
    }
    let tag = info.latest.context("no release found")?;
    if !info.newer {
        bail!("already at the latest release ({tag})");
    }
    // `tag` passed parse_version: v and digits and dots only.
    let script = format!(
        "set -e; f=$(mktemp); trap 'rm -f \"$f\"' EXIT; \
         curl -fsSL --proto '=https' -o \"$f\" {RELEASES}/download/{tag}/install.sh; \
         how=; sh \"$f\" --version {tag} --no-claude </dev/null || how=--failed; \
         {} _updated --from {} $how",
        paths::THORN_BIN,
        env!("CARGO_PKG_VERSION")
    );
    sys::run(
        "systemd-run",
        &[
            "--unit",
            UPDATE_UNIT,
            "--collect",
            "--quiet",
            "--description",
            "blackthorn: update",
            "/bin/sh",
            "-c",
            &script,
        ],
    )?;
    Ok(tag)
}
