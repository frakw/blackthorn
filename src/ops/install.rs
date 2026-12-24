//! The agents' programs on the hub: which version is there, and installing or updating each.

use super::*;
use crate::agents::Installer;

pub const CODEX_UNIT: &str = "blackthorn-codex-install.service";
pub(super) const CODEX_INSTALLER: &str = "https://chatgpt.com/codex/install.sh";
/// Where OpenAI's installer puts Codex for the hub: root-owned, so spaces
/// run it but cannot change it.
pub(super) const CODEX_DIR: &str = "/opt/codex";

/// The unit an agent's program is installed by.
pub fn program_unit(which: Installer) -> &'static str {
    match which {
        Installer::Claude => CLAUDE_UNIT,
        Installer::Codex => CODEX_UNIT,
        Installer::Antigravity => ANTIGRAVITY_UNIT,
        Installer::OpenCode => OPENCODE_UNIT,
        Installer::Grok => GROK_UNIT,
    }
}

/// The installer of an agent the hub installs by itself.
pub fn installer_of(agent: &str) -> Result<Installer> {
    let (cfg, _) = ctx::read_only()?;
    let spec = cfg
        .spec(agent)
        .with_context(|| format!("no agent {agent}"))?;
    spec.install
        .with_context(|| format!("{agent} is put in place by hand, at {}", spec.bin.display()))
}

/// How an agent's program stands on the hub.
pub fn program_view(which: Installer) -> Result<ProgramView> {
    match which {
        Installer::Claude => claude_view(),
        Installer::Codex => codex_view(),
        Installer::Antigravity => antigravity_view(),
        Installer::OpenCode => listed_view(crate::agents::OPENCODE, OPENCODE_UNIT),
        Installer::Grok => listed_view(crate::agents::GROK, GROK_UNIT),
    }
}

/// Installs or updates an agent's program, in the background.
pub fn program_install(which: Installer) -> Result<()> {
    match which {
        Installer::Claude => claude_install(),
        Installer::Codex => codex_install(),
        Installer::Antigravity => antigravity_install(),
        Installer::OpenCode => opencode_install(),
        Installer::Grok => grok_install(),
    }
}

/// One of the agents' programs on the hub (Claude Code, Codex, Antigravity),
/// for the Settings page.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProgramView {
    /// `codex --version`, when installed.
    pub version: Option<String>,
    /// An install or update is running.
    pub running: bool,
    /// The last one failed (see its journal).
    pub failed: bool,
}

pub fn codex_view() -> Result<ProgramView> {
    let (cfg, _) = ctx::read_only()?;
    let st = sys::unit_state(CODEX_UNIT);
    Ok(ProgramView {
        version: codex_version(&cfg),
        running: matches!(st.as_str(), "active" | "activating"),
        failed: st == "failed",
    })
}

/// Installs or updates Codex with OpenAI's installer, in its own systemd
/// unit, into /opt/codex, and links `codex_bin` to it. Spaces running
/// Codex pick up the new version when they restart.
pub fn codex_install() -> Result<()> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    installer_free(CODEX_UNIT, "Codex")?;
    let bin = cfg.codex_bin.to_str().context("codex_bin path")?;
    if !bin.starts_with('/') || bin.contains(|c: char| c == '\'' || c.is_whitespace()) {
        bail!("codex_bin must be a plain absolute path");
    }
    let script = format!(
        "set -eu; umask 022; t=$(mktemp -d); trap 'rm -rf \"$t\"' EXIT; \
         curl -fsSL --proto '=https' -o \"$t/install.sh\" {CODEX_INSTALLER}; \
         mkdir -p {CODEX_DIR}; \
         HOME=\"$t\" CODEX_HOME={CODEX_DIR} CODEX_INSTALL_DIR={CODEX_DIR}/bin CODEX_NON_INTERACTIVE=1 \
         sh \"$t/install.sh\" </dev/null; \
         chmod -R go+rX,go-w {CODEX_DIR}; \
         {CODEX_DIR}/bin/codex --version; \
         ln -sfn {CODEX_DIR}/bin/codex '{bin}.new'; mv -Tf '{bin}.new' '{bin}'"
    );
    run_installer(CODEX_UNIT, "blackthorn: install Codex", &script)
}

/// Runs an install script in a systemd unit of its own, so it outlives the
/// request that started it and its output is in the journal.
pub(super) fn run_installer(unit: &str, what: &str, script: &str) -> Result<()> {
    sys::run(
        "systemd-run",
        &[
            "--unit",
            unit,
            "--quiet",
            "--description",
            what,
            "/bin/sh",
            "-c",
            script,
        ],
    )?;
    Ok(())
}

/// Clears an install unit's last failure; refused while one runs.
pub(super) fn installer_free(unit: &str, what: &str) -> Result<()> {
    if matches!(sys::unit_state(unit).as_str(), "active" | "activating") {
        bail!("{what} is already being installed (journalctl -u {unit})");
    }
    let _ = sys::systemctl(&["reset-failed", unit]);
    Ok(())
}

// ---------------------------------------------------------------- antigravity

pub const ANTIGRAVITY_UNIT: &str = "blackthorn-antigravity-install.service";
/// Where the Antigravity CLI goes: root-owned, so spaces run it but cannot
/// change it (nor can its own updater).
pub(super) const ANTIGRAVITY_DIR: &str = "/opt/antigravity";
/// Where Google lists the newest Antigravity CLI for each platform.
pub(super) const ANTIGRAVITY_MANIFESTS: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";

pub fn antigravity_version(cfg: &Config) -> Option<String> {
    if !cfg.antigravity_bin.exists() {
        return None;
    }
    sys::output(
        "timeout",
        &["20", cfg.antigravity_bin.to_str()?, "--version"],
    )
    .ok()
    .and_then(|v| {
        v.lines()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim().to_string())
    })
}

/// The Antigravity CLI on the hub, for the Settings page: as for Codex.
pub fn antigravity_view() -> Result<ProgramView> {
    let (cfg, _) = ctx::read_only()?;
    let st = sys::unit_state(ANTIGRAVITY_UNIT);
    Ok(ProgramView {
        version: antigravity_version(&cfg),
        running: matches!(st.as_str(), "active" | "activating"),
        failed: st == "failed",
    })
}

/// Installs or updates the Antigravity CLI, in its own systemd unit: the
/// newest build Google lists for this platform, checked against the
/// SHA-512 the list gives, into /opt/antigravity; `antigravity_bin` links
/// to it. Antigravity spaces use the new version once restarted. Gemini
/// CLI as v0.25 installed it (Node.js and all, in /opt/gemini) goes.
pub fn antigravity_install() -> Result<()> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    installer_free(ANTIGRAVITY_UNIT, "Antigravity")?;
    let bin = cfg
        .antigravity_bin
        .to_str()
        .context("antigravity_bin path")?;
    if !bin.starts_with('/') || bin.contains(|c: char| c == '\'' || c.is_whitespace()) {
        bail!("antigravity_bin must be a plain absolute path");
    }
    let d = ANTIGRAVITY_DIR;
    let m = ANTIGRAVITY_MANIFESTS;
    let script = format!(
        "set -eu; umask 022; t=$(mktemp -d); trap 'rm -rf \"$t\"' EXIT; \
         case $(uname -m) in x86_64|amd64) a=amd64 ;; aarch64|arm64) a=arm64 ;; \
           *) echo \"no Antigravity CLI for $(uname -m)\" >&2; exit 1 ;; esac; \
         if ldd /bin/ls 2>&1 | grep -q musl; then a=${{a}}_musl; fi; \
         curl -fsSL --proto '=https' -o \"$t/m.json\" {m}/linux_$a.json; \
         field() {{ sed -n \"s/.*\\\"$1\\\"[[:space:]]*:[[:space:]]*\\\"\\([^\\\"]*\\)\\\".*/\\1/p\" \"$t/m.json\" | head -1; }}; \
         v=$(field version); u=$(field url); h=$(field sha512); \
         case $u in https://storage.googleapis.com/*) ;; \
           *) echo \"unexpected download address: $u\" >&2; exit 1 ;; esac; \
         if [ ${{#h}} -ne 128 ]; then echo 'the list gives no SHA-512' >&2; exit 1; fi; \
         echo \"Antigravity CLI $v\"; \
         curl -fsSL --proto '=https' -o \"$t/agy.tar.gz\" \"$u\"; \
         echo \"$h  $t/agy.tar.gz\" | sha512sum -c --quiet -; \
         tar -xzf \"$t/agy.tar.gz\" -C \"$t\" --no-same-owner antigravity; \
         mkdir -p {d}; chmod 755 {d}; \
         install -m 755 -o root -g root \"$t/antigravity\" {d}/agy.new; mv -f {d}/agy.new {d}/agy; \
         ln -sfn {d}/agy '{bin}.new'; mv -Tf '{bin}.new' '{bin}'; \
         if [ -f /usr/local/bin/gemini ] && grep -q 'Written by blackthorn: Gemini CLI' /usr/local/bin/gemini; then \
           rm -f /usr/local/bin/gemini; rm -rf /opt/gemini; echo 'removed Gemini CLI'; fi; \
         HOME=\"$t\" timeout 60 '{bin}' --version"
    );
    run_installer(
        ANTIGRAVITY_UNIT,
        "blackthorn: install Antigravity CLI",
        &script,
    )
}

// ---------------------------------------------------------------- claude

pub const CLAUDE_UNIT: &str = "blackthorn-claude-install.service";
pub(super) const CLAUDE_INSTALLER: &str = "https://claude.ai/install.sh";

/// Claude Code on the hub, for the Settings page: as for Codex.
pub fn claude_view() -> Result<ProgramView> {
    let (cfg, _) = ctx::read_only()?;
    let st = sys::unit_state(CLAUDE_UNIT);
    Ok(ProgramView {
        version: claude_version(&cfg),
        running: matches!(st.as_str(), "active" | "activating"),
        failed: st == "failed",
    })
}

/// Installs or updates Claude Code with Anthropic's installer, in its own
/// systemd unit: it installs into a throwaway home, and the binary is
/// copied to `claude_bin`, root-owned, where spaces run it but cannot
/// change it. New Claude sessions use the new version; running ones keep
/// theirs until the space restarts.
pub fn claude_install() -> Result<()> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    installer_free(CLAUDE_UNIT, "Claude Code")?;
    let bin = cfg.claude_bin.to_str().context("claude_bin path")?;
    if !bin.starts_with('/') || bin.contains(|c: char| c == '\'' || c.is_whitespace()) {
        bail!("claude_bin must be a plain absolute path");
    }
    let script = format!(
        "set -eu; umask 022; t=$(mktemp -d); trap 'rm -rf \"$t\"' EXIT; \
         curl -fsSL --proto '=https' -o \"$t/install.sh\" {CLAUDE_INSTALLER}; \
         HOME=\"$t\" CLAUDE_INSTALL_ALLOW_SUDO=1 bash \"$t/install.sh\" </dev/null; \
         src=$(readlink -f \"$t/.local/bin/claude\"); test -x \"$src\"; \
         \"$src\" --version; \
         install -o root -g root -m 755 \"$src\" '{bin}.new'; mv -Tf '{bin}.new' '{bin}'"
    );
    run_installer(CLAUDE_UNIT, "blackthorn: install Claude Code", &script)
}

// ---------------------------------------------------------------- opencode, grok

pub const OPENCODE_UNIT: &str = "blackthorn-opencode-install.service";
pub const GROK_UNIT: &str = "blackthorn-grok-install.service";
/// Where OpenCode goes: root-owned, so spaces run it but cannot change it.
pub(super) const OPENCODE_DIR: &str = "/opt/opencode";
/// The Agent Client Protocol's own list of agents: for each, its newest
/// version, where to get it for each platform, and the SHA-256 of that.
pub(super) const REGISTRY: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
/// Where OpenCode's maker publishes it; the list may name no other place.
pub(super) const OPENCODE_RELEASES: &str =
    "https://github.com/anomalyco/opencode/releases/download/";
pub(super) const GROK_INSTALLER: &str = "https://x.ai/cli/install.sh";

/// The first line of what `bin --version` prints, if it is there.
pub fn program_version(bin: &Path) -> Option<String> {
    if !bin.exists() {
        return None;
    }
    sys::output("timeout", &["20", bin.to_str()?, "--version"])
        .ok()
        .and_then(|v| {
            v.lines()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim().to_string())
        })
}

/// A program the table lists (OpenCode, Grok), for the Settings page.
fn listed_view(agent: &str, unit: &str) -> Result<ProgramView> {
    let (cfg, _) = ctx::read_only()?;
    let st = sys::unit_state(unit);
    Ok(ProgramView {
        version: cfg.spec(agent).and_then(|s| program_version(&s.bin)),
        running: matches!(st.as_str(), "active" | "activating"),
        failed: st == "failed",
    })
}

/// Where the table has an agent's program, as a word a script may hold in
/// single quotes.
fn listed_bin(cfg: &Config, agent: &str) -> Result<String> {
    let spec = cfg.spec(agent).context("no such agent")?;
    if spec.install.is_none() {
        bail!(
            "{} is set up under [agents.{agent}] in config.toml: it is put in place by hand, at {}",
            spec.product,
            spec.bin.display()
        );
    }
    let bin = spec.bin.to_str().context("the program's path")?.to_string();
    if !bin.starts_with('/') || bin.contains(|c: char| c == '\'' || c.is_whitespace()) {
        bail!("the program's path must be a plain absolute path");
    }
    Ok(bin)
}

/// What the ACP registry says of an agent for a platform ("linux-x86_64",
/// "linux-aarch64-musl"): its version, the archive's address, and the
/// archive's SHA-256. Each is checked to be a plain word of its kind, as a
/// script reads them.
pub fn registry_entry(
    registry: &str,
    id: &str,
    platform: &str,
) -> Result<(String, String, String)> {
    let v: serde_json::Value = serde_json::from_str(registry).context("reading the registry")?;
    let agent = v["agents"]
        .as_array()
        .and_then(|a| a.iter().find(|a| a["id"] == id))
        .with_context(|| format!("the registry lists no {id}"))?;
    let dist = &agent["distribution"]["binary"][platform];
    if dist.is_null() {
        bail!("the registry has no {id} for {platform}");
    }
    let word = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
    let (version, url, sum) = (
        word(&agent["version"]),
        word(&dist["archive"]),
        word(&dist["sha256"]),
    );
    let plain = |s: &str| {
        !s.is_empty()
            && s.len() <= 300
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-+/:".contains(c))
    };
    if !plain(&version) || version.contains(['/', ':']) {
        bail!("the registry gives no version of {id}");
    }
    if !plain(&url) || !url.starts_with("https://") {
        bail!("the registry gives no address for {id}");
    }
    if sum.len() != 64 || !sum.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("the registry gives no SHA-256 for {id}");
    }
    Ok((version, url, sum))
}

/// Installs or updates OpenCode, in its own systemd unit: the version the
/// ACP registry lists for this platform, from its maker's releases,
/// checked against the SHA-256 the registry gives, into /opt/opencode;
/// its program's path links to it. OpenCode spaces use the new version
/// once restarted.
pub fn opencode_install() -> Result<()> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    installer_free(OPENCODE_UNIT, "OpenCode")?;
    let bin = listed_bin(&cfg, crate::agents::OPENCODE)?;
    let (d, thorn, id) = (OPENCODE_DIR, paths::THORN_BIN, crate::agents::OPENCODE);
    let script = format!(
        "set -eu; umask 022; t=$(mktemp -d); trap 'rm -rf \"$t\"' EXIT; \
         case $(uname -m) in x86_64|amd64) a=x86_64 ;; aarch64|arm64) a=aarch64 ;; \
           *) echo \"no OpenCode for $(uname -m)\" >&2; exit 1 ;; esac; \
         if ldd /bin/ls 2>&1 | grep -q musl; then a=$a-musl; fi; \
         curl -fsSL --proto '=https' -o \"$t/registry.json\" {REGISTRY}; \
         r=$({thorn} _registry {id} linux-$a < \"$t/registry.json\"); set -- $r; v=$1; u=$2; h=$3; \
         case $u in {OPENCODE_RELEASES}*) ;; \
           *) echo \"unexpected download address: $u\" >&2; exit 1 ;; esac; \
         echo \"OpenCode $v\"; \
         curl -fsSL --proto '=https' -o \"$t/opencode.tar.gz\" \"$u\"; \
         echo \"$h  $t/opencode.tar.gz\" | sha256sum -c --quiet -; \
         mkdir \"$t/x\"; tar -xzf \"$t/opencode.tar.gz\" -C \"$t/x\" --no-same-owner; \
         src=$(find \"$t/x\" -type f -name opencode | head -1); test -n \"$src\"; \
         mkdir -p {d}; chmod 755 {d}; \
         install -m 755 -o root -g root \"$src\" {d}/opencode.new; mv -f {d}/opencode.new {d}/opencode; \
         ln -sfn {d}/opencode '{bin}.new'; mv -Tf '{bin}.new' '{bin}'; \
         HOME=\"$t\" timeout 60 '{bin}' --version"
    );
    run_installer(OPENCODE_UNIT, "blackthorn: install OpenCode", &script)
}

/// Installs or updates Grok Build with xAI's installer, in its own systemd
/// unit: it installs into a throwaway home, and the program is copied to
/// its path, root-owned, where spaces run it but cannot change it (nor
/// can its own updater). Grok spaces use the new version once restarted.
pub fn grok_install() -> Result<()> {
    sys::require_root()?;
    let (cfg, _) = ctx::read_only()?;
    installer_free(GROK_UNIT, "Grok Build")?;
    let bin = listed_bin(&cfg, crate::agents::GROK)?;
    let script = format!(
        "set -eu; umask 022; t=$(mktemp -d); trap 'rm -rf \"$t\"' EXIT; \
         curl -fsSL --proto '=https' -o \"$t/install.sh\" {GROK_INSTALLER}; \
         touch \"$t/began\"; \
         HOME=\"$t\" bash \"$t/install.sh\" </dev/null; \
         src=$(find \"$t\" \\( -type f -o -type l \\) -name grok | head -1); \
         if [ -z \"$src\" ]; then \
           src=$(command -v grok || true); \
           if [ -z \"$src\" ] || [ ! \"$src\" -nt \"$t/began\" ]; then \
             echo 'the installer ended without a grok program this could find' >&2; exit 1; fi; fi; \
         src=$(readlink -f \"$src\"); test -x \"$src\"; \
         HOME=\"$t\" timeout 60 \"$src\" --version; \
         if [ \"$src\" != \"$(readlink -f '{bin}' 2>/dev/null || true)\" ]; then \
           install -o root -g root -m 755 \"$src\" '{bin}.new'; mv -Tf '{bin}.new' '{bin}'; fi; \
         HOME=\"$t\" timeout 60 '{bin}' --version >/dev/null || {{ \
           echo 'grok does not run from {bin} by itself: it needs more than its one file' >&2; exit 1; }}"
    );
    run_installer(GROK_UNIT, "blackthorn: install Grok Build", &script)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_names_a_version_an_address_and_a_sum() {
        let sum = "5".repeat(64);
        let r = format!(
            r#"{{"version":"1.0.0","agents":[{{"id":"other","version":"9"}},
            {{"id":"opencode","version":"2.6.7","distribution":{{"binary":{{
              "linux-x86_64":{{"archive":"https://github.com/anomalyco/opencode/releases/download/v2.6.7/opencode-linux-x64.tar.gz","cmd":"./opencode","args":["acp"],"sha256":"{sum}"}},
              "linux-aarch64":{{"archive":"https://example.com/a b","sha256":"{sum}"}},
              "darwin-aarch64":{{"archive":"https://example.com/x.zip","sha256":"short"}}}}}}}}]}}"#
        );
        let (v, u, h) = registry_entry(&r, "opencode", "linux-x86_64").unwrap();
        assert_eq!(v, "2.6.7");
        assert!(u.starts_with(OPENCODE_RELEASES) && u.ends_with("opencode-linux-x64.tar.gz"));
        assert_eq!(h, sum);
        // What a script could not hold as one plain word is refused.
        let no = |id: &str, p: &str| registry_entry(&r, id, p).unwrap_err().to_string();
        assert!(no("opencode", "linux-aarch64").contains("no address"));
        assert!(no("opencode", "darwin-aarch64").contains("no SHA-256"));
        assert!(no("opencode", "linux-riscv64").contains("has no opencode for"));
        assert!(no("grok-build", "linux-x86_64").contains("lists no grok-build"));
        assert!(no("other", "linux-x86_64").contains("has no other for"));
        assert!(registry_entry("not json", "opencode", "linux-x86_64").is_err());
    }
}
