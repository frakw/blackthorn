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
    }
}

/// How an agent's program stands on the hub.
pub fn program_view(which: Installer) -> Result<ProgramView> {
    match which {
        Installer::Claude => claude_view(),
        Installer::Codex => codex_view(),
        Installer::Antigravity => antigravity_view(),
    }
}

/// Installs or updates an agent's program, in the background.
pub fn program_install(which: Installer) -> Result<()> {
    match which {
        Installer::Claude => claude_install(),
        Installer::Codex => codex_install(),
        Installer::Antigravity => antigravity_install(),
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
