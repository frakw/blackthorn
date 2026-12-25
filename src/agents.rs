//! Every agent blackthorn runs, in one table: Claude Code, Codex,
//! Antigravity, OpenCode and Grok, which it knows by itself, and those of
//! `[agents.X]` in config.toml. What the rest of the hub does for an agent it decides by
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
/// OpenCode (`opencode acp`), built in since v0.39: behind the hub's ACP
/// bridge, signed in with its own `opencode auth login`, in a terminal
/// the hub shows.
pub const OPENCODE: &str = "opencode";
pub const OPENCODE_BIN: &str = "/usr/local/bin/opencode";
/// xAI's Grok Build (`grok agent stdio`), built in since v0.39: behind the
/// hub's ACP bridge, signed in with a device code (`grok login
/// --device-auth`, in a terminal the hub shows) or an xAI API key.
pub const GROK: &str = "grok";
pub const GROK_BIN: &str = "/usr/local/bin/grok";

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
    /// A command of the agent's own, run in a terminal the hub shows:
    /// what it prints is on the page, and what you answer is typed in.
    /// It is signed in once the command ends well.
    Shown,
}

impl SignIn {
    /// The hub does it, from the web UI or `thorn login`.
    pub fn by_hub(self) -> bool {
        self != SignIn::Terminal
    }

    /// An API key signs it in as well. (One signed in in a terminal the
    /// hub shows: if the table names the variable its key goes in, see
    /// `AgentSpec::takes_key`.)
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
    OpenCode,
    Grok,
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
    /// `SignIn::Shown`: the arguments of its sign-in command, after its
    /// program. None given: the way to sign in in a terminal that the
    /// agent itself offers over ACP, if it offers one.
    pub login: Vec<String>,
    /// The file under its home that is there once it is signed in.
    pub credentials: Option<String>,
    /// The variable an API key is given to it in (by the ACP bridge).
    pub key_env: Option<String>,
    pub remote: Option<Remote>,
    /// As it comes it runs commands and changes files without asking
    /// (OpenCode: its own settings can make it ask). The hub counts such
    /// a space as one that skips permission prompts.
    pub free_hand: bool,
    /// None: put in place by hand, where config.toml says.
    pub install: Option<Installer>,
    /// A folder under its home, and a file in it, for instructions that
    /// hold wherever a chat starts (chats begun in its maker's app need
    /// not start in the work folder).
    pub global_rules: Option<(String, String)>,
}

/// A space may run several agents of one kind, each signed in to an
/// account of its own. The first is named after its kind ("claude"), the
/// others after their kind and what tells them apart ("claude.work",
/// "claude.2"): an agent's name in a space is `KIND` or `KIND.ACCOUNT`.
pub const ACCOUNT_SEP: char = '.';

/// The kind of agent a space's agent is: "claude" of "claude.work".
pub fn kind(id: &str) -> &str {
    id.split_once(ACCOUNT_SEP).map_or(id, |(k, _)| k)
}

/// What tells a space's agent from its others of the kind: "work" of
/// "claude.work"; None for the one named after the kind.
pub fn account(id: &str) -> Option<&str> {
    id.split_once(ACCOUNT_SEP).map(|(_, a)| a)
}

/// A name for an account: short, and plain enough for an address.
pub fn account_ok(name: &str) -> bool {
    (1..=20).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
}

/// One of blackthorn's own agents, with its program where blackthorn
/// installs it (`Config::spec` has it where config.toml says).
pub fn built_in(id: &str) -> Option<AgentSpec> {
    let id = kind(id);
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
        login: Vec::new(),
        credentials: None,
        key_env: None,
        remote: None,
        free_hand: false,
        install: None,
        global_rules: None,
    };
    Some(match id {
        // Nothing of its tells from outside whether it has an account
        // with one of its providers: it starts as it is, and the bridge
        // says when it asks for a sign-in.
        OPENCODE => AgentSpec {
            install: Some(Installer::OpenCode),
            args: vec!["acp".into()],
            sign_in: SignIn::Shown,
            login: vec!["auth".into(), "login".into()],
            free_hand: true,
            ..own("OpenCode", "OpenCode", Drive::Acp, OPENCODE_BIN)
        },
        GROK => AgentSpec {
            install: Some(Installer::Grok),
            args: vec!["agent".into(), "stdio".into()],
            sign_in: SignIn::Shown,
            login: vec!["login".into(), "--device-auth".into()],
            credentials: Some(".grok/auth.json".into()),
            key_env: Some("XAI_API_KEY".into()),
            ..own("Grok", "Grok Build", Drive::Acp, GROK_BIN)
        },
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
pub const BUILT_IN: [&str; 5] = [CLAUDE, CODEX, ANTIGRAVITY, OPENCODE, GROK];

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

/// An agent's name to show: "Claude", "Codex", "Antigravity", or its
/// own; with its account, for one of several of a kind: "Claude (work)".
pub fn title(id: &str) -> String {
    let k = kind(id);
    let t = built_in(k).map_or_else(|| k.to_string(), |s| s.title);
    match account(id) {
        Some(a) => format!("{t} ({a})"),
        None => t,
    }
}

impl AgentSpec {
    /// An API key signs it in (as well).
    pub fn takes_key(&self) -> bool {
        self.sign_in.api_key() || (self.sign_in == SignIn::Shown && self.key_env.is_some())
    }
}

/// An agent of `[agents.X]` in config.toml.
fn custom(id: &str, a: &crate::config::Agent) -> AgentSpec {
    AgentSpec {
        id: id.to_string(),
        title: id.to_string(),
        product: id.to_string(),
        built_in: false,
        drive: if a.acp { Drive::Acp } else { Drive::Command },
        bin: a.bin.clone(),
        args: a.args.clone(),
        instructions: a.instructions.clone(),
        // Behind the bridge its terminal is the bridge's: its sign-in gets
        // one of its own, which the hub shows.
        sign_in: if a.acp {
            SignIn::Shown
        } else {
            SignIn::Terminal
        },
        login: a.login.clone(),
        credentials: None,
        key_env: a.key_env.clone().filter(|_| a.acp),
        remote: None,
        free_hand: false,
        install: None,
        global_rules: None,
    }
}

impl Config {
    /// What blackthorn knows of an agent; None for one that is neither
    /// built in nor in config.toml (any more).
    pub fn spec(&self, id: &str) -> Option<AgentSpec> {
        let id = kind(id);
        let own = self.agents.get(id);
        if let Some(mut s) = built_in(id) {
            match id {
                CLAUDE => {
                    s.bin = self.claude_bin.clone();
                    s.args = self.claude_args.clone();
                }
                CODEX => s.bin = self.codex_bin.clone(),
                ANTIGRAVITY => s.bin = self.antigravity_bin.clone(),
                // The agents built in since v0.39 may have been set up
                // under [agents] before: such a hub keeps its own.
                _ => {
                    if let Some(a) = own {
                        return Some(if a.acp {
                            AgentSpec {
                                bin: a.bin.clone(),
                                args: a.args.clone(),
                                instructions: a.instructions.clone(),
                                install: None,
                                login: if a.login.is_empty() {
                                    s.login
                                } else {
                                    a.login.clone()
                                },
                                key_env: a.key_env.clone().or(s.key_env),
                                ..s
                            }
                        } else {
                            custom(id, a)
                        });
                    }
                }
            }
            return Some(s);
        }
        Some(custom(id, own?))
    }

    pub fn agent_exists(&self, name: &str) -> bool {
        self.spec(name).is_some()
    }

    /// Whether an agent is one of blackthorn's own (Claude Code, Codex,
    /// Antigravity), rather than one configured under [agents].
    pub fn built_in(agent: &str) -> bool {
        BUILT_IN.contains(&kind(agent))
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
    fn one_of_several_of_a_kind() {
        assert_eq!((kind("claude"), account("claude")), ("claude", None));
        assert_eq!(
            (kind("claude.work"), account("claude.work")),
            ("claude", Some("work"))
        );
        assert_eq!(title("claude"), "Claude");
        assert_eq!(title("codex.2"), "Codex (2)");
        assert_eq!(title("aider.x"), "aider (x)");
        assert!(account_ok("work") && account_ok("2") && account_ok("a-b_c"));
        assert!(!account_ok("") && !account_ok("a.b") && !account_ok("-a") && !account_ok("a b"));
        let c = Config::default();
        let a = c.spec("claude.work").unwrap();
        assert_eq!((a.id.as_str(), a.drive), ("claude", Drive::ClaudeTmux));
        assert!(Config::built_in("codex.work") && c.bridged("antigravity.2"));
        assert_eq!(drive_of("codex.work", false), Drive::CodexAppServer);
    }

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
            [
                "claude",
                "codex",
                "antigravity",
                "opencode",
                "grok",
                "aider",
                "goose"
            ]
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
        // An ACP agent of config.toml signs in in a terminal the hub
        // shows, with its command if config.toml names one.
        let goose = c.spec("goose").unwrap();
        assert_eq!(goose.drive, Drive::Acp);
        assert_eq!(goose.sign_in, SignIn::Shown);
        assert!(goose.login.is_empty() && !goose.takes_key() && goose.install.is_none());
        // The two built in since v0.39.
        let opencode = c.spec(OPENCODE).unwrap();
        assert_eq!(opencode.bin, PathBuf::from(OPENCODE_BIN));
        assert_eq!(opencode.args, ["acp"]);
        assert_eq!(opencode.login, ["auth", "login"]);
        assert!(opencode.built_in && opencode.drive == Drive::Acp && !opencode.takes_key());
        assert_eq!(opencode.install, Some(Installer::OpenCode));
        assert!(opencode.credentials.is_none() && opencode.free_hand);
        let grok = c.spec(GROK).unwrap();
        assert_eq!(grok.args, ["agent", "stdio"]);
        assert_eq!(grok.login, ["login", "--device-auth"]);
        assert_eq!(grok.sign_in, SignIn::Shown);
        assert!(grok.takes_key() && grok.sign_in.by_hub() && !grok.free_hand);
        assert_eq!(grok.key_env.as_deref(), Some("XAI_API_KEY"));
        assert_eq!(grok.credentials.as_deref(), Some(".grok/auth.json"));
        // A hub that set one of them up under [agents] before keeps its
        // own: behind the bridge with what blackthorn knows of its
        // sign-in, or as the plain command it was.
        let mine: Config = toml::from_str(
            "[agents.opencode]\nbin = \"/home/me/opencode\"\nargs = [\"acp\", \"--x\"]\nacp = true\n\
             [agents.grok]\nbin = \"/home/me/grok\"\n\
             [agents.goose]\nbin = \"/usr/local/bin/goose\"\nacp = true\nlogin = [\"configure\"]\n\
             key_env = \"GOOSE_KEY\"\n",
        )
        .unwrap();
        let opencode = mine.spec(OPENCODE).unwrap();
        assert_eq!(opencode.bin, PathBuf::from("/home/me/opencode"));
        assert_eq!(opencode.args, ["acp", "--x"]);
        assert_eq!(opencode.login, ["auth", "login"]);
        assert!(opencode.install.is_none() && opencode.sign_in == SignIn::Shown);
        let grok = mine.spec(GROK).unwrap();
        assert_eq!(grok.drive, Drive::Command);
        assert!(!grok.built_in && grok.sign_in == SignIn::Terminal && grok.key_env.is_none());
        let goose = mine.spec("goose").unwrap();
        assert_eq!(goose.login, ["configure"]);
        assert!(goose.takes_key());
        assert_eq!(mine.agent_names().len(), 6);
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
