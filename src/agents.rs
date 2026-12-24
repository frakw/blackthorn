//! Every agent blackthorn runs, in one table: Claude Code, Codex and
//! Antigravity, which it knows by itself, and those of `[agents.X]` in
//! config.toml. What the rest of the hub does for an agent it decides by
//! what this table says of it (how it is driven, how it signs in, what
//! reaches it from its maker's app), not by its name.

use crate::config::Config;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const CLAUDE: &str = "claude";
/// OpenAI's Codex CLI, built in since v0.14: behind the hub's bridge,
/// signed in from the web UI (a device code or an API key).
pub const CODEX: &str = "codex";
pub const CODEX_BIN: &str = "/usr/local/bin/codex";
/// Google's Antigravity CLI (`agy acp`), built in since v0.26 in place of
/// Gemini CLI, which Google stopped serving to personal accounts: behind
/// the hub's ACP bridge, signed in with a Google account or a Gemini API
/// key.
pub const ANTIGRAVITY: &str = "antigravity";
pub const ANTIGRAVITY_BIN: &str = "/usr/local/bin/agy";

/// How the hub talks to an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drive {
    /// Claude Code in the space's tmux: read off its terminal and its
    /// transcripts, typed into.
    ClaudeTmux,
    /// Codex's app server behind `thorn _codex`.
    CodexAppServer,
    /// The Agent Client Protocol behind `thorn _acp`.
    Acp,
    /// A command in the space's terminal: no chats on the hub.
    Command,
}

impl Drive {
    /// Behind one of the hub's bridges: its chats are on the web page.
    pub fn bridged(self) -> bool {
        matches!(self, Drive::CodexAppServer | Drive::Acp)
    }
}

/// How an agent is signed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignIn {
    /// On its own terminal: the hub has no part in it.
    #[default]
    Terminal,
    /// Claude Code's: a link opened anywhere, its code pasted back.
    ClaudeLink,
    /// Codex's: a code entered on OpenAI's page; or an API key.
    DeviceCode,
    /// Antigravity's: a Google account (a link, its code pasted back); or
    /// a Gemini API key.
    GoogleLink,
}

impl SignIn {
    /// The hub does it, from the web UI or `thorn login`.
    pub fn by_hub(self) -> bool {
        self != SignIn::Terminal
    }

    /// An API key signs it in as well.
    pub fn api_key(self) -> bool {
        matches!(self, SignIn::DeviceCode | SignIn::GoogleLink)
    }
}

/// Its maker's own app, reaching a space's chats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Remote {
    /// Claude's Remote Control.
    Claude,
    /// The Codex app, paired with a code.
    Codex,
    /// The Antigravity app, by the space's name there.
    Antigravity,
}

/// The hub's own way to put an agent's program in place and keep it up
/// to date (Settings, `thorn agent install`): each maker's installer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installer {
    Claude,
    Codex,
    Antigravity,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentSpec {
    /// "claude", "codex", "antigravity", or its name under `[agents]`.
    pub id: String,
    /// The name to show: "Claude", "Codex", "Antigravity", or its id.
    pub title: String,
    /// The program's name: "Claude Code", "Codex", "Antigravity".
    pub product: String,
    /// One of blackthorn's own, not one from config.toml.
    pub built_in: bool,
    pub drive: Drive,
    pub bin: PathBuf,
    /// Arguments before a space's own.
    pub args: Vec<String>,
    /// The file it reads its instructions from, in its work folder.
    pub instructions: String,
    pub sign_in: SignIn,
    /// The file under its home that is there once it is signed in.
    pub credentials: Option<String>,
    /// The variable an API key is given to it in (by the ACP bridge).
    pub key_env: Option<String>,
    pub remote: Option<Remote>,
    /// None: put in place by hand, where config.toml says.
    pub install: Option<Installer>,
    /// A folder under its home, and a file in it, for instructions that
    /// hold wherever a chat starts (chats begun in its maker's app need
    /// not start in the work folder).
    pub global_rules: Option<(String, String)>,
}

/// One of blackthorn's own agents, with its program where blackthorn
/// installs it (`Config::spec` has it where config.toml says).
pub fn built_in(id: &str) -> Option<AgentSpec> {
    let own = |title: &str, product: &str, drive, bin: &str| AgentSpec {
        id: id.to_string(),
        title: title.into(),
        product: product.into(),
        built_in: true,
        drive,
        bin: bin.into(),
        args: Vec::new(),
        instructions: "AGENTS.md".into(),
        sign_in: SignIn::Terminal,
        credentials: None,
        key_env: None,
        remote: None,
        install: None,
        global_rules: None,
    };
    Some(match id {
        CLAUDE => AgentSpec {
            install: Some(Installer::Claude),
            instructions: "CLAUDE.md".into(),
            sign_in: SignIn::ClaudeLink,
            credentials: Some(".claude/.credentials.json".into()),
            remote: Some(Remote::Claude),
            ..own(
                "Claude",
                "Claude Code",
                Drive::ClaudeTmux,
                "/usr/local/bin/claude",
            )
        },
        CODEX => AgentSpec {
            install: Some(Installer::Codex),
            sign_in: SignIn::DeviceCode,
            credentials: Some(".codex/auth.json".into()),
            remote: Some(Remote::Codex),
            ..own("Codex", "Codex", Drive::CodexAppServer, CODEX_BIN)
        },
        ANTIGRAVITY => AgentSpec {
            install: Some(Installer::Antigravity),
            args: vec!["acp".into()],
            sign_in: SignIn::GoogleLink,
            // A mark the hub's sign-in leaves once `agy acp --login`
            // succeeds: Antigravity keeps its own in the system keyring,
            // or where it likes.
            credentials: Some(format!(
                "{}/{}",
                crate::acp_bridge::STORE,
                crate::ops::GOOGLE_MARK
            )),
            key_env: Some("GEMINI_API_KEY".into()),
            remote: Some(Remote::Antigravity),
            global_rules: Some((".gemini".into(), "GEMINI.md".into())),
            ..own("Antigravity", "Antigravity", Drive::Acp, ANTIGRAVITY_BIN)
        },
        _ => return None,
    })
}

/// The built-in agents' ids, in the order they are listed.
pub const BUILT_IN: [&str; 3] = [CLAUDE, CODEX, ANTIGRAVITY];

/// How an agent is driven, for places that have no settings at hand: a
/// built-in's own way; any other is behind the ACP bridge if that left
/// its store in the agent's home (`acp_home`), else a command.
pub fn drive_of(id: &str, acp_home: bool) -> Drive {
    match built_in(id) {
        Some(s) => s.drive,
        None if acp_home => Drive::Acp,
        None => Drive::Command,
    }
}

/// An agent's name to show: "Claude", "Codex", "Antigravity", or its own.
pub fn title(id: &str) -> String {
    built_in(id).map_or_else(|| id.to_string(), |s| s.title)
}

impl Config {
    /// What blackthorn knows of an agent; None for one that is neither
    /// built in nor in config.toml (any more).
    pub fn spec(&self, id: &str) -> Option<AgentSpec> {
        if let Some(mut s) = built_in(id) {
            match s.drive {
                Drive::ClaudeTmux => {
                    s.bin = self.claude_bin.clone();
                    s.args = self.claude_args.clone();
                }
                Drive::CodexAppServer => s.bin = self.codex_bin.clone(),
                _ => s.bin = self.antigravity_bin.clone(),
            }
            return Some(s);
        }
        let a = self.agents.get(id)?;
        Some(AgentSpec {
            id: id.to_string(),
            title: id.to_string(),
            product: id.to_string(),
            built_in: false,
            drive: if a.acp { Drive::Acp } else { Drive::Command },
            bin: a.bin.clone(),
            args: a.args.clone(),
            instructions: a.instructions.clone(),
            sign_in: SignIn::Terminal,
            credentials: None,
            key_env: None,
            remote: None,
            install: None,
            global_rules: None,
        })
    }

    pub fn agent_exists(&self, name: &str) -> bool {
        self.spec(name).is_some()
    }

    /// Whether an agent is one of blackthorn's own (Claude Code, Codex,
    /// Antigravity), rather than one configured under [agents].
    pub fn built_in(agent: &str) -> bool {
        BUILT_IN.contains(&agent)
    }

    /// How an agent is driven; one that is gone, as a command.
    pub fn drive(&self, agent: &str) -> Drive {
        self.spec(agent).map_or(Drive::Command, |s| s.drive)
    }

    /// Whether an agent speaks ACP behind the hub's bridge (`thorn _acp`).
    pub fn acp(&self, agent: &str) -> bool {
        self.drive(agent) == Drive::Acp
    }

    /// Whether an agent's chats are on the hub's web page, behind a bridge:
    /// Codex, or an ACP agent.
    pub fn bridged(&self, agent: &str) -> bool {
        self.drive(agent).bridged()
    }

    /// The file an agent reads its instructions from.
    pub fn instructions_file(&self, agent: &str) -> String {
        self.spec(agent)
            .map_or_else(|| "CLAUDE.md".into(), |s| s.instructions)
    }

    pub fn agent_names(&self) -> Vec<String> {
        let mut v: Vec<String> = BUILT_IN.iter().map(|s| s.to_string()).collect();
        v.extend(self.agents.keys().filter(|k| !Self::built_in(k)).cloned());
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_says_what_the_names_did() {
        let c: Config = toml::from_str(
            "claude_bin = \"/opt/claude\"\nclaude_args = [\"--x\"]\ncodex_bin = \"/opt/codex\"\n\
             [agents.aider]\nbin = \"/usr/local/bin/aider\"\ninstructions = \"CONVENTIONS.md\"\n\
             [agents.goose]\nbin = \"/usr/local/bin/goose\"\nargs = [\"acp\"]\nacp = true\n\
             [agents.codex]\nbin = \"/tmp/not-this\"\n",
        )
        .unwrap();
        assert_eq!(
            c.agent_names(),
            ["claude", "codex", "antigravity", "aider", "goose"]
        );
        assert!(c.agent_names().iter().all(|n| c.spec(n).is_some()));
        let claude = c.spec(CLAUDE).unwrap();
        assert_eq!(claude.drive, Drive::ClaudeTmux);
        assert_eq!(claude.bin, PathBuf::from("/opt/claude"));
        assert_eq!(claude.args, ["--x"]);
        assert_eq!(claude.sign_in, SignIn::ClaudeLink);
        assert!(!claude.sign_in.api_key() && claude.sign_in.by_hub());
        // A built-in's name in [agents] does not replace it.
        let codex = c.spec(CODEX).unwrap();
        assert_eq!(codex.bin, PathBuf::from("/opt/codex"));
        assert!(codex.built_in && codex.drive.bridged() && codex.sign_in.api_key());
        assert_eq!(codex.credentials.as_deref(), Some(".codex/auth.json"));
        let agy = c.spec(ANTIGRAVITY).unwrap();
        assert_eq!(agy.bin, PathBuf::from(ANTIGRAVITY_BIN));
        assert_eq!(agy.args, ["acp"]);
        assert_eq!(agy.drive, Drive::Acp);
        assert_eq!(agy.key_env.as_deref(), Some("GEMINI_API_KEY"));
        assert_eq!(agy.remote, Some(Remote::Antigravity));
        let aider = c.spec("aider").unwrap();
        assert_eq!(aider.drive, Drive::Command);
        assert!(!aider.built_in && !aider.sign_in.by_hub() && aider.remote.is_none());
        assert_eq!(aider.instructions, "CONVENTIONS.md");
        assert_eq!(c.spec("goose").unwrap().drive, Drive::Acp);
        assert!(c.spec("gone").is_none());
        assert_eq!(c.drive("gone"), Drive::Command);
        assert_eq!(c.instructions_file("gone"), "CLAUDE.md");
        assert_eq!(title(CLAUDE), "Claude");
        assert_eq!(title("aider"), "aider");
        assert_eq!(drive_of(CODEX, false), Drive::CodexAppServer);
        assert_eq!(drive_of("goose", true), Drive::Acp);
        assert_eq!(drive_of("aider", false), Drive::Command);
    }

    /// Outside this file nothing asks an agent's name to decide what to do
    /// for it: it asks the table. (Claude's name still stands for its tmux
    /// drive in places; and where an agent is looked up by name, such as
    /// `space.run(CODEX)` for Codex's own pairing, that is no decision.)
    #[test]
    fn nothing_else_decides_by_name() {
        // Old pages and links say "codex" for a space's only bridged agent.
        let allowed = ["None if !strict && a == crate::config::CODEX && bridged.len() == 1"];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        let mut dirs = vec![src.clone()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                match e.path() {
                    p if p.is_dir() => dirs.push(p),
                    p if p.extension().is_some_and(|x| x == "rs") => files.push(p),
                    _ => {}
                }
            }
        }
        assert!(files.len() > 40, "{files:?}");
        let mut found = Vec::new();
        for file in files {
            let name = file.strip_prefix(&src).unwrap().display().to_string();
            if name == "agents.rs" {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            for (n, line) in text.lines().enumerate() {
                if allowed.iter().any(|a| line.contains(a)) {
                    continue;
                }
                for word in ["CODEX", "ANTIGRAVITY"] {
                    for (at, _) in line.match_indices(word) {
                        let before = line[..at]
                            .trim_end_matches(|c: char| {
                                c.is_ascii_alphanumeric() || c == '_' || c == ':'
                            })
                            .trim_end();
                        let after = line[at + word.len()..].trim_start();
                        let named = line[at + word.len()..]
                            .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
                        if !named
                            && (before.ends_with("==")
                                || before.ends_with("!=")
                                || after.starts_with("=>")
                                || after.starts_with("=="))
                        {
                            found.push(format!("{name}:{}: {}", n + 1, line.trim()));
                        }
                    }
                }
            }
        }
        assert!(
            found.is_empty(),
            "decided by an agent's name:\n{}",
            found.join("\n")
        );
    }
}
