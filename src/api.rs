//! `thorn _api`: the root half of the web UI.
//!
//! It listens only on a Unix socket (/run/blackthorn-api/api.sock) that the
//! web user's group may open. The web process forwards each request with
//! the browser's session token; this process checks passwords and TOTP
//! codes, keeps the sessions, and calls the same `ops` functions as the
//! command line. So the process that parses HTTP from the network has no
//! privileges, and cannot act without a logged-in user.
//!
//! Protocol: one JSON request per connection, one JSON response back.

use crate::bridge::At;
use crate::config::CODEX;
use crate::ops::{self, Action, NewSpace};
use crate::webauth::{self, Users};
use crate::{ctx, paths, sys};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod auth;
#[cfg(test)]
mod names;
mod run;
use auth::*;
#[cfg(test)]
pub use names::*;
use run::*;

const MAX_FAILURES: u32 = 5;
const LOCKOUT: u64 = 15 * 60;
/// Files for chats come this way too (in base64).
const MAX_REQUEST: u64 = 16 << 20;
const NOT_LOGGED_IN: &str = "not logged in";

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub csrf: Option<String>,
    #[serde(default)]
    pub client: Option<IpAddr>,
    /// The browser's User-Agent, to tell logins apart.
    #[serde(default)]
    pub agent: Option<String>,
    /// The token that unlocks typing into chats on this browser.
    #[serde(default)]
    pub chat: Option<String>,
    pub op: Op,
}

/// `code` fields are a fresh TOTP code, asked again for the operations that
/// can do the most harm.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    WebConfig,
    Login {
        user: String,
        password: String,
        code: String,
        /// Unlock this browser for typing into chats too, with the same
        /// code (which works once).
        #[serde(default)]
        chat: bool,
    },
    Logout,
    Whoami,
    Overview,
    /// The account's logins, and the browsers that may type into chats.
    SessionList,
    /// Ends one of them (by its id from SessionList).
    SessionEnd {
        id: String,
    },
    /// Ends every login and chat unlock of the account but this browser's.
    SessionEndOthers,
    /// Root commands asked for by spaces with root on approval: those the
    /// account may decide on (manage), waiting first; `all`: decided too.
    AskList {
        #[serde(default)]
        all: bool,
    },
    /// Approves or refuses one (needs the chat unlock, and manage).
    AskDecide {
        id: String,
        approve: bool,
        #[serde(default)]
        reason: String,
    },
    /// Lets this browser type into chats, for the login lifetime: asks the
    /// password and a code again.
    ChatUnlock {
        password: String,
        code: String,
    },
    /// Shares a space with an account, or (level None) stops.
    SpaceShare {
        name: String,
        account: String,
        level: Option<crate::state::Level>,
        code: String,
    },
    /// Gives a space to another account (None: the hub admins).
    SpaceOwner {
        name: String,
        account: Option<String>,
        code: String,
    },
    /// The web accounts' names, to share with.
    AccountNames,
    /// A chat's transcript from an offset (None: its latest part), and
    /// what its terminal shows.
    ChatFeed {
        name: String,
        id: String,
        from: Option<u64>,
        /// Instead: the messages before this offset (Load earlier).
        #[serde(default)]
        before: Option<u64>,
    },
    /// A chat, whole, to export: Claude's, or (bridged) Codex's or an ACP
    /// agent's.
    ChatExport {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        id: String,
        #[serde(default)]
        bridged: bool,
    },
    /// Moves a chat to another space (a Claude chat to a space with Claude,
    /// whole), or carries it over into a new chat there.
    ChatMove {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        id: String,
        #[serde(default)]
        bridged: bool,
        to: String,
    },
    /// Imports a chat from a file (base64): a Claude Code transcript, a
    /// Codex session, or a chat blackthorn exported.
    ChatImport {
        name: String,
        filename: String,
        data: String,
    },
    /// The slash commands a space's chats know.
    ChatCommands {
        name: String,
    },
    /// Types a message into a chat (needs the chat unlock).
    ChatSend {
        name: String,
        id: String,
        text: String,
    },
    /// Presses Escape, or a choice's number (needs the chat unlock).
    ChatKey {
        name: String,
        id: String,
        key: String,
    },
    /// Saves a file for a chat (base64; needs the chat unlock).
    ChatUpload {
        name: String,
        id: String,
        filename: String,
        data: String,
    },
    /// A Codex space's chats (see bridge.rs).
    CodexChats {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        /// The archived ones instead.
        #[serde(default)]
        archived: bool,
    },
    /// A Codex chat's latest turns, unless nothing changed since `since`.
    CodexFeed {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        id: String,
        #[serde(default)]
        since: u64,
        #[serde(default)]
        turns: u32,
    },
    /// Starts a Codex chat with its first message (needs the chat unlock).
    CodexNew {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        text: String,
        /// Files added, and the model and effort chosen.
        #[serde(default)]
        with: crate::bridge::With,
        /// Its name (empty: Codex names it).
        #[serde(default)]
        title: String,
    },
    /// Sends a message to a Codex chat (needs the chat unlock).
    CodexSend {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        id: String,
        text: String,
        #[serde(default)]
        with: crate::bridge::With,
    },
    /// Saves a file for a Codex space's chats (base64; needs the chat
    /// unlock). Its path, to send with a message.
    CodexUpload {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        filename: String,
        data: String,
    },
    /// The models Codex offers in a space, and their efforts.
    CodexModels {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
    },
    /// Sends the messages held in a chat's queue after a stop or an error
    /// (needs the chat unlock).
    CodexResume {
        name: String,
        #[serde(default)]
        agent: Option<String>,
        id: String,
    },
    /// Takes a message out of a chat's queue (needs the chat unlock).
    CodexUnqueue {
        name: String,
        #[serde(default)]
        agent: Option<String>,
        id: String,
        key: u64,
    },
    /// A picture sent with a message (base64), to show it in the chat.
    ChatPicture {
        name: String,
        agent: String,
        file: String,
    },
    /// Stops what Codex is doing in a chat (needs the chat unlock).
    CodexStop {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        id: String,
    },
    /// Answers what Codex asks (needs the chat unlock).
    CodexAnswer {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        id: String,
        ask: u64,
        decision: String,
        #[serde(default)]
        answers: std::collections::BTreeMap<String, String>,
    },
    CodexRename {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        id: String,
        title: String,
    },
    CodexArchive {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        id: String,
    },
    /// Brings an archived chat back into the list.
    CodexUnarchive {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        id: String,
    },
    /// Deletes a Codex chat for good.
    CodexDelete {
        name: String,
        /// Which of the space\'s agents (see bridge::At).
        #[serde(default)]
        agent: Option<String>,
        id: String,
    },
    /// Remote Control of a Codex space: on, connected, and its name in the
    /// Codex app.
    CodexRemote {
        name: String,
    },
    /// Turns it on or off (the space restarts).
    CodexRemoteSet {
        name: String,
        on: bool,
    },
    /// Remote Control of an Antigravity space, for the Antigravity app:
    /// on or off (no restart).
    AntigravityRemoteSet {
        name: String,
        on: bool,
    },
    /// The name the Antigravity app lists it under ("": its Remote Control
    /// name).
    AntigravityName {
        name: String,
        app_name: String,
        #[serde(default)]
        code: String,
    },
    /// Which permission requests of the space's ACP agent (Antigravity)
    /// the hub allows by itself. Allowing more needs a code.
    AgentAutoAllow {
        name: String,
        /// Which, where the space has several behind the ACP bridge.
        #[serde(default)]
        agent: Option<String>,
        allow: crate::state::AutoAllow,
        #[serde(default)]
        code: String,
    },
    /// A code to pair a device's Codex app with the space.
    CodexPair {
        name: String,
        code: String,
    },
    /// The devices paired with it.
    CodexDevices {
        name: String,
    },
    CodexUnpair {
        name: String,
        device: String,
    },
    SpaceNew {
        space: NewSpace,
        /// A fresh code: a new space may be given root on a machine.
        #[serde(default)]
        code: String,
    },
    SpaceRm {
        name: String,
        purge: bool,
        /// Its folder on its machine (/srv/<name>) too.
        #[serde(default)]
        purge_data: bool,
        code: String,
    },
    SpaceRename {
        old: String,
        new: String,
        rc_name: Option<String>,
        code: String,
    },
    SpaceControl {
        action: Action,
        names: Vec<String>,
        /// Only this agent of theirs (None: each).
        #[serde(default)]
        agent: Option<String>,
    },
    SpaceScreen {
        name: String,
        /// Its first agent's terminal, else this one's.
        #[serde(default)]
        agent: Option<String>,
    },
    SpaceSend {
        name: String,
        #[serde(default)]
        agent: Option<String>,
        text: Option<String>,
        key: Option<String>,
        enter: bool,
    },
    LoginStart {
        name: String,
        #[serde(default)]
        agent: Option<String>,
    },
    LoginFinish {
        name: String,
        #[serde(default)]
        agent: Option<String>,
        code: String,
    },
    LoginCancel {
        name: String,
        #[serde(default)]
        agent: Option<String>,
    },
    /// What a sign-in in a terminal the hub shows has on its screen.
    LoginScreen {
        name: String,
        #[serde(default)]
        agent: Option<String>,
    },
    /// Types into that terminal: an answer to what the sign-in asks.
    LoginSend {
        name: String,
        #[serde(default)]
        agent: Option<String>,
        text: Option<String>,
        key: Option<String>,
        enter: bool,
    },
    /// Adds an agent to a space: another AI that may do what the space
    /// may, so it takes the step-up code.
    AgentAdd {
        name: String,
        /// Its kind ("claude"); a space may have several of a kind.
        agent: String,
        code: String,
        /// What to call this one among the space's others of the kind
        /// ("work": claude.work). None: numbered.
        #[serde(default)]
        account: Option<String>,
    },
    /// Takes an agent from a space; its files are archived, or deleted
    /// with `purge`.
    AgentRm {
        name: String,
        agent: String,
        #[serde(default)]
        purge: bool,
        code: String,
    },
    /// Signs a Codex space in with an OpenAI API key.
    LoginApiKey {
        name: String,
        /// Codex or Antigravity (None: the one the space has).
        #[serde(default)]
        agent: Option<String>,
        key: String,
    },
    /// A space's secrets (never their values).
    SecretList {
        name: String,
    },
    /// Every space's secrets: the list to go through after a break-in.
    SecretAll,
    /// Sets a space's secret (new, or a new value).
    SecretSet {
        name: String,
        secret: String,
        value: String,
        #[serde(default)]
        options: crate::secrets::Options,
        code: String,
    },
    SecretRm {
        name: String,
        secret: String,
        code: String,
    },
    /// SSH certificates: the CAs, the machines trusting them, the latest.
    CaShow,
    /// Makes the recovery key (again, with `replace`): its private half,
    /// shown once.
    CaRecovery {
        #[serde(default)]
        replace: bool,
        code: String,
    },
    /// Removes blackthorn's key line from a machine that takes its
    /// certificates.
    HostDropKey {
        name: String,
        code: String,
    },
    /// Turns the from="..." limit of a machine's key lines off (`open`) or
    /// on again.
    HostOpenFrom {
        name: String,
        open: bool,
        code: String,
    },
    /// The Antigravity CLI on the hub: its version, an install running.
    AntigravityShow,
    /// Installs or updates the Antigravity CLI on the hub.
    AntigravityInstall {
        code: String,
    },
    /// Claude Code on the hub: its version, an install running.
    ClaudeShow,
    /// Installs or updates Claude Code on the hub.
    ClaudeInstall {
        code: String,
    },
    /// The program of an agent the hub installs (OpenCode, Grok): its
    /// version, an install running.
    ProgramShow {
        agent: String,
    },
    /// Installs or updates it.
    ProgramInstall {
        agent: String,
        code: String,
    },
    /// Codex on the hub: its version, an install running.
    CodexShow,
    /// Installs or updates Codex on the hub.
    CodexInstall {
        code: String,
    },
    /// Lets a space work on one more machine (admins: like making a space).
    SpaceConnect {
        name: String,
        host: String,
        access: crate::state::Access,
        code: String,
    },
    /// Takes a machine from a space. Needs no code: it only takes away.
    SpaceDisconnect {
        name: String,
        host: String,
    },
    HostScan {
        target: String,
        port: u16,
    },
    HostAdd {
        name: String,
        target: String,
        port: u16,
        keys: Vec<String>,
        code: String,
    },
    HostRm {
        name: String,
        code: String,
    },
    HostBlock {
        name: String,
        duration: Option<String>,
        reason: Option<String>,
    },
    HostUnblock {
        name: String,
    },
    HostPubkey {
        name: String,
    },
    HostCheck {
        name: String,
    },
    HostRescan {
        name: String,
    },
    HostRescanConfirm {
        name: String,
        keys: Vec<String>,
        code: String,
    },
    HostMoveScan {
        name: String,
        target: String,
        port: u16,
    },
    HostMove {
        name: String,
        target: String,
        port: u16,
        keys: Vec<String>,
        /// The keys are not the ones recorded: it was reinstalled.
        #[serde(default)]
        new_keys: bool,
        code: String,
    },
    ConfigShow,
    ConfigSet {
        changes: Vec<(String, String)>,
        code: String,
    },
    TailnetPeers,
    /// Tailscale on the hub.
    TailscaleShow,
    TailscaleInstall {
        code: String,
    },
    /// Signs the hub in to Tailscale.
    TailscaleUp {
        code: String,
    },
    /// Tailscale's web interface on or off.
    TailscaleWeb {
        on: bool,
        code: String,
    },
    ChatList {
        name: String,
    },
    /// Whether a space's agents have mailboxes: one may then ask another
    /// for things, so it takes the step-up code.
    SpaceMail {
        name: String,
        on: bool,
        code: String,
    },
    /// A space's letters, the newest first.
    MailList {
        name: String,
    },
    /// A new conversation (id None), or an earlier one, becomes the one a
    /// one-conversation space runs.
    ChatOpen {
        name: String,
        id: Option<String>,
        /// A new chat's name.
        #[serde(default)]
        title: Option<String>,
        /// A new chat: with which of the space's Claudes (None: its
        /// first).
        #[serde(default)]
        agent: Option<String>,
    },
    /// Gives a space root on one of its machines (`host`: needed when it
    /// has several): for a time ("8h"), "forever" or "ask". `take`: from
    /// the space that has it there.
    SpaceRoot {
        name: String,
        #[serde(default)]
        host: Option<String>,
        duration: String,
        #[serde(default)]
        take: bool,
        code: String,
    },
    /// Takes a space's root back. Needs no code: it only takes away.
    SpaceRootOff {
        name: String,
        #[serde(default)]
        host: Option<String>,
    },
    /// A space's usual login on one of its machines. Up (to user) takes a
    /// code; down does not.
    SpaceAccess {
        name: String,
        #[serde(default)]
        host: Option<String>,
        access: crate::state::Access,
        #[serde(default)]
        code: String,
    },
    HostSetup {
        name: String,
        code: String,
    },
    /// The latest commands a space ran.
    Activity {
        name: String,
        limit: usize,
    },
    HostRename {
        old: String,
        new: String,
        code: String,
    },
    AccountRename {
        new: String,
        code: String,
    },
    /// The logged-in account's language for the web UI ("auto": the hub's
    /// default, else the browser's).
    LangSet {
        lang: String,
    },
    NotifyShow,
    NotifySet {
        url: String,
        /// None keeps the current token.
        token: Option<String>,
        code: String,
    },
    NotifyTest,
    /// A WebAuthn challenge: purpose "login" (no session needed),
    /// "register" or "step_up".
    PasskeyBegin {
        purpose: String,
    },
    /// Logs in with a passkey (instead of password and code).
    PasskeyLogin {
        answer: crate::webauthn::Answer,
    },
    PasskeyAdd {
        name: String,
        answer: crate::webauthn::Answer,
        code: String,
    },
    PasskeyRm {
        id: String,
        code: String,
    },
    ChatRm {
        name: String,
        id: String,
    },
    /// Stops a chat the hub started in a window of its own.
    ChatStop {
        name: String,
        id: String,
    },
    SpaceRemote {
        name: String,
        on: bool,
    },
    /// What an agent of a space is called: `to` is its own name ("work":
    /// claude.work), empty for its kind's alone.
    AgentRename {
        name: String,
        agent: String,
        to: String,
        code: String,
    },
    /// Whether a space's agents may read each other's chats: what one of
    /// them read, the others then may, so it takes the step-up code.
    SpaceShareChats {
        name: String,
        on: bool,
        code: String,
    },
    UpdateCheck {
        refresh: bool,
    },
    Update {
        code: String,
    },
    /// The logged-in account.
    Account,
    AccountPassword {
        current: String,
        new: String,
        code: String,
    },
    /// A new authenticator secret to scan; it replaces the old one only
    /// once AccountTotpFinish gets a code made from it.
    AccountTotpBegin {
        code: String,
    },
    AccountTotpFinish {
        code: String,
    },
}

impl Op {
    fn name(&self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v.get("op").and_then(|o| o.as_str().map(String::from)))
            .unwrap_or_default()
    }

    /// Reading needs a session; changing anything also needs the CSRF value.
    fn changes_state(&self) -> bool {
        !matches!(
            self,
            Op::WebConfig
                | Op::Login { .. }
                | Op::Whoami
                | Op::Overview
                | Op::SessionList
                | Op::AccountNames
                | Op::ChatFeed { .. }
                | Op::ChatExport { .. }
                | Op::ChatPicture { .. }
                | Op::ChatCommands { .. }
                | Op::CodexChats { .. }
                | Op::CodexFeed { .. }
                | Op::CodexModels { .. }
                | Op::CodexRemote { .. }
                | Op::CodexDevices { .. }
                | Op::SpaceScreen { .. }
                | Op::LoginScreen { .. }
                | Op::HostPubkey { .. }
                | Op::ConfigShow
                | Op::TailnetPeers
                | Op::TailscaleShow
                | Op::ChatList { .. }
                | Op::MailList { .. }
                | Op::Activity { .. }
                | Op::UpdateCheck { .. }
                | Op::CodexShow
                | Op::ProgramShow { .. }
                | Op::ClaudeShow
                | Op::AntigravityShow
                | Op::CaShow
                | Op::SecretList { .. }
                | Op::SecretAll
                | Op::Account
                | Op::NotifyShow
                | Op::PasskeyLogin { .. }
        )
    }

    /// What the journal keeps: changes and logins. Reads (pages polling
    /// screens, feeds and lists) only when they fail.
    fn worth_logging(&self) -> bool {
        self.changes_state()
            || matches!(
                self,
                Op::Login { .. } | Op::PasskeyLogin { .. } | Op::ChatExport { .. }
            )
    }

    /// Typing into a chat needs this browser's chat unlock.
    fn needs_chat_unlock(&self) -> bool {
        matches!(
            self,
            Op::ChatSend { .. }
                | Op::ChatKey { .. }
                // Typing into a space's terminal is typing to its agent,
                // and Stop ends what it does.
                | Op::SpaceSend { .. }
                | Op::ChatStop { .. }
                | Op::ChatUpload { .. }
                | Op::AskDecide { .. }
                | Op::CodexNew { .. }
                | Op::CodexSend { .. }
                | Op::CodexUpload { .. }
                | Op::CodexStop { .. }
                | Op::CodexResume { .. }
                | Op::CodexUnqueue { .. }
                | Op::CodexAnswer { .. }
                | Op::ChatMove { .. }
                | Op::ChatImport { .. }
        )
    }

    fn step_up_code(&self) -> Option<&str> {
        match self {
            Op::SpaceRm { code, .. }
            | Op::SpaceNew { code, .. }
            | Op::AgentAdd { code, .. }
            | Op::AgentRm { code, .. }
            | Op::SpaceConnect { code, .. }
            | Op::HostAdd { code, .. }
            | Op::HostRm { code, .. }
            | Op::HostRescanConfirm { code, .. }
            | Op::HostMove { code, .. }
            | Op::ConfigSet { code, .. }
            | Op::Update { code, .. }
            | Op::CodexInstall { code }
            | Op::ProgramInstall { code, .. }
            | Op::ClaudeInstall { code }
            | Op::AntigravityInstall { code }
            | Op::CodexPair { code, .. }
            | Op::CaRecovery { code, .. }
            | Op::HostDropKey { code, .. }
            | Op::HostOpenFrom { code, .. }
            | Op::AntigravityName { code, .. }
            | Op::SecretSet { code, .. }
            | Op::SecretRm { code, .. }
            | Op::AccountPassword { code, .. }
            | Op::AccountTotpBegin { code }
            | Op::SpaceRename { code, .. }
            | Op::HostRename { code, .. }
            | Op::AccountRename { code, .. }
            | Op::NotifySet { code, .. }
            | Op::PasskeyAdd { code, .. }
            | Op::PasskeyRm { code, .. }
            | Op::SpaceRoot { code, .. }
            | Op::HostSetup { code, .. }
            | Op::TailscaleInstall { code }
            | Op::TailscaleUp { code }
            | Op::TailscaleWeb { code, .. }
            | Op::SpaceShare { code, .. }
            | Op::SpaceShareChats { code, .. }
            | Op::AgentRename { code, .. }
            | Op::SpaceMail { code, .. }
            | Op::SpaceOwner { code, .. } => Some(code),
            Op::SpaceAccess { access, code, .. } if *access != crate::state::Access::Readonly => {
                Some(code)
            }
            Op::AgentAutoAllow { allow, code, .. } if !allow.is_ask() => Some(code),
            _ => None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub data: serde_json::Value,
}

/// A login, or a chat unlock. Kept by the hash of its token.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Session {
    /// Shown, and used to end it; not the token.
    id: String,
    user: String,
    #[serde(default)]
    csrf: String,
    created: u64,
    last_seen: u64,
    /// "password", "passkey"; "chat" for a chat unlock.
    #[serde(default)]
    how: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    ip: Option<IpAddr>,
    #[serde(default)]
    login_ip: Option<IpAddr>,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    sessions: HashMap<String, Session>,
    #[serde(default)]
    unlocks: HashMap<String, Session>,
}

/// What the account's logins page shows of one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionView {
    pub id: String,
    /// A login, or a chat unlock.
    pub chat: bool,
    pub how: String,
    pub browser: String,
    pub os: String,
    pub device: String,
    pub agent: String,
    pub ip: Option<IpAddr>,
    pub login_ip: Option<IpAddr>,
    pub created: u64,
    pub last_seen: u64,
    pub expires: u64,
    /// This browser's.
    pub current: bool,
}

#[derive(Default)]
struct Server {
    sessions: HashMap<String, Session>,
    unlocks: HashMap<String, Session>,
    /// When the sessions were last written to disk.
    saved: u64,
    /// When the settings were read: web.session_hours in seconds, and how
    /// long a login may go unused (None: as long as it lasts).
    lifetime: Option<(u64, u64, Option<u64>)>,
    /// Failed logins per account and per client address.
    failures: HashMap<String, (u32, u64)>,
    /// `claude --version` is slow; cache it (when read, for which binary).
    claude_version: Option<(u64, Option<std::time::SystemTime>, Option<String>)>,
    /// Asking GitHub for the latest release, at most every few hours.
    update: Option<(u64, ops::UpdateInfo)>,
    /// Authenticator secrets being set up, per account.
    pending_totp: HashMap<String, (String, u64)>,
    /// WebAuthn challenges handed out: challenge -> (purpose, account,
    /// expiry). Each is used once.
    challenges: HashMap<String, (String, Option<String>, u64)>,
}

const CHALLENGE_TTL: u64 = 300;

/// A token as it is kept: its SHA-256, so the file does not hold them.
fn token_key(token: &str) -> String {
    webauth::hex(ring::digest::digest(&ring::digest::SHA256, token.as_bytes()).as_ref())
}

/// The longest a browser's User-Agent is kept.
fn agent_of(a: Option<&str>) -> String {
    a.unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect()
}

impl Server {
    fn load() -> Server {
        let stored: Stored = std::fs::read_to_string(paths::WEB_SESSIONS_FILE)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Server {
            sessions: stored.sessions,
            unlocks: stored.unlocks,
            ..Server::default()
        }
    }

    /// Writes the sessions now, or (`force` false) if a minute has passed.
    fn save(&mut self, now: u64, force: bool) {
        if !force && now < self.saved + 60 {
            return;
        }
        self.saved = now;
        let stored = Stored {
            sessions: self.sessions.clone(),
            unlocks: self.unlocks.clone(),
        };
        if let Ok(text) = serde_json::to_string(&stored) {
            if let Err(e) = sys::write_file(Path::new(paths::WEB_SESSIONS_FILE), &text, 0o600, None)
            {
                eprintln!("api: saving the web sessions: {e:#}");
            }
        }
    }

    /// How long a login (and a chat unlock) lasts.
    fn lifetime(&mut self, now: u64) -> u64 {
        self.limits(now).0
    }

    /// How long a login lasts, and may go unused.
    fn limits(&mut self, now: u64) -> (u64, Option<u64>) {
        match self.lifetime {
            Some((at, secs, idle)) if now < at + 60 => (secs, idle),
            _ => {
                let web = crate::config::Config::load(Path::new(paths::CONFIG_FILE))
                    .map(|c| c.web)
                    .unwrap_or_default();
                let secs = u64::from(web.session_hours.clamp(1, 720)) * 3600;
                let idle = web
                    .idle_logout
                    .then(|| u64::from(web.idle_minutes.clamp(1, 1440)) * 60);
                self.lifetime = Some((now, secs, idle));
                (secs, idle)
            }
        }
    }

    /// Drops what has expired; writes the change.
    fn expire(&mut self, now: u64) {
        let (life, idle) = self.limits(now);
        let before = self.sessions.len() + self.unlocks.len();
        self.sessions.retain(|_, x| {
            idle.map_or(true, |i| now.saturating_sub(x.last_seen) < i)
                && now.saturating_sub(x.created) < life
        });
        self.unlocks
            .retain(|_, x| now.saturating_sub(x.created) < life);
        if self.sessions.len() + self.unlocks.len() != before {
            self.save(now, true);
        }
    }
}

const UPDATE_EVERY: u64 = 6 * 3600;
const PENDING_TOTP: u64 = 10 * 60;

pub fn serve() -> Result<()> {
    sys::require_root()?;
    crate::sys::die_on_panic();
    let sock = Path::new(paths::API_SOCKET);
    if !Path::new(paths::API_DIR).is_dir() {
        bail!(
            "{} is missing; run me from blackthorn-api.service",
            paths::API_DIR
        );
    }
    let _ = std::fs::remove_file(sock);
    let listener = UnixListener::bind(sock).context("binding the API socket")?;
    let web = sys::lookup_user(paths::WEB_USER)
        .with_context(|| format!("user {} is missing; run thorn init", paths::WEB_USER))?;
    sys::chown(sock, 0, web.gid)?;
    std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o660))?;
    eprintln!("blackthorn api: listening on {}", sock.display());

    let server = Arc::new(Mutex::new(Server::load()));
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let server = server.clone();
        std::thread::spawn(move || {
            let _ = handle(conn, &server);
        });
    }
    Ok(())
}

fn handle(conn: UnixStream, server: &Mutex<Server>) -> Result<()> {
    // Only the web user (and root) may talk to us; the socket mode already
    // says so, and the peer credentials double-check it.
    let peer = sys::peer_cred(&conn)?.uid;
    let web_uid = sys::lookup_user(paths::WEB_USER).map(|u| u.uid);
    if peer != 0 && Some(peer) != web_uid {
        bail!("refusing uid {peer}");
    }
    conn.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut line = String::new();
    BufReader::new((&conn).take_limit(MAX_REQUEST)).read_line(&mut line)?;
    let resp = match serde_json::from_str::<Request>(&line) {
        Ok(req) => {
            let (op, worth) = (req.op.name(), req.op.worth_logging());
            let client = req.client;
            let r = dispatch(req, server);
            let who = r.1.as_deref().unwrap_or("-");
            match &r.0 {
                Ok(_) if worth => eprintln!("api: {who} from {} {op}: ok", show(client)),
                Ok(_) => {}
                // A page opened before logging in asks who is there.
                Err(e) if !worth && e.to_string() == NOT_LOGGED_IN => {}
                Err(e) => eprintln!(
                    "api: {who} from {} {op}: {}",
                    show(client),
                    e.to_string().lines().next().unwrap_or("")
                ),
            }
            r.0
        }
        Err(e) => Err(anyhow::anyhow!("bad request: {e}")),
    };
    let resp = match resp {
        Ok(data) => Response {
            ok: true,
            error: None,
            data,
        },
        Err(e) => Response {
            ok: false,
            error: Some(format!("{e:#}")),
            data: serde_json::Value::Null,
        },
    };
    let mut conn = conn;
    serde_json::to_writer(&mut conn, &resp)?;
    conn.write_all(b"\n")?;
    Ok(())
}

fn show(c: Option<IpAddr>) -> String {
    c.map(|c| c.to_string()).unwrap_or_else(|| "?".into())
}

trait TakeLimit: std::io::Read + Sized {
    fn take_limit(self, n: u64) -> std::io::Take<Self> {
        self.take(n)
    }
}
impl<R: std::io::Read> TakeLimit for R {}

type Out = (Result<serde_json::Value>, Option<String>);

fn json<T: Serialize>(v: T) -> Result<serde_json::Value> {
    Ok(serde_json::to_value(v)?)
}

fn dispatch(req: Request, server: &Mutex<Server>) -> Out {
    let now = crate::state::now();
    match &req.op {
        Op::WebConfig => {
            // The web process needs the TLS key to serve HTTPS; it gets it
            // here because it cannot read the key file itself.
            let r = ctx::read_only().and_then(|(cfg, _)| {
                Ok(serde_json::json!({
                    "listen": cfg.web.listen,
                    "lang": cfg.web.language,
                    "hub": sys::hostname(),
                    "tls": crate::tls::material(&cfg)?,
                }))
            });
            return (r, None);
        }
        Op::Login {
            user,
            password,
            code,
            chat,
        } => {
            return (
                login(server, user, password, code, *chat, &req, now),
                Some(user.clone()),
            )
        }
        Op::PasskeyBegin { purpose } if purpose == "login" => {
            return (passkey_begin(server, "login", None, now), None);
        }
        Op::PasskeyLogin { answer } => return passkey_login(server, answer, &req, now),
        _ => {}
    }

    // Everything else needs a live session.
    let user = {
        let mut s = server.lock().expect("lock");
        s.expire(now);
        let Some(tok) = req.token.as_deref() else {
            return (Err(anyhow::anyhow!(NOT_LOGGED_IN)), None);
        };
        let Some(sess) = s.sessions.get_mut(&token_key(tok)) else {
            return (Err(anyhow::anyhow!(NOT_LOGGED_IN)), None);
        };
        if req.op.changes_state()
            && !req
                .csrf
                .as_deref()
                .is_some_and(|c| webauth::same(c, &sess.csrf))
        {
            return (Err(anyhow::anyhow!("stale form; reload the page")), None);
        }
        sess.last_seen = now;
        if req.client.is_some() {
            sess.ip = req.client;
        }
        let user = sess.user.clone();
        if req.op.needs_chat_unlock() {
            let unlocked = req
                .chat
                .as_deref()
                .and_then(|t| s.unlocks.get_mut(&token_key(t)))
                .filter(|x| x.user == user);
            match unlocked {
                Some(x) => {
                    x.last_seen = now;
                    if req.client.is_some() {
                        x.ip = req.client;
                    }
                }
                None => {
                    return (
                        Err(anyhow::anyhow!(
                            "this browser may not type into chats yet: unlock it with your password and a code"
                        )),
                        Some(user),
                    )
                }
            }
        }
        s.save(now, false);
        user
    };
    let admin = match Users::load(Path::new(paths::WEB_USERS_FILE))
        .ok()
        .and_then(|u| u.users.get(&user).map(|x| x.admin))
    {
        Some(a) => a,
        None => return (Err(anyhow::anyhow!("this account is gone")), Some(user)),
    };
    if let Err(e) = authorize(&req.op, &user, admin) {
        return (Err(e), Some(user));
    }
    if let Some(code) = req.op.step_up_code() {
        if let Err(e) = check_step_up(server, &user, code, now) {
            return (Err(e), Some(user));
        }
    }
    // What chats said and ran, shown on the web: with any secret's value
    // masked.
    let shows_chats = matches!(
        req.op,
        Op::ChatFeed { .. }
            | Op::ChatExport { .. }
            | Op::CodexFeed { .. }
            | Op::SpaceScreen { .. }
            | Op::Activity { .. }
            | Op::ChatList { .. }
            | Op::MailList { .. }
            | Op::CodexChats { .. }
            | Op::AskList { .. }
            | Op::AskDecide { .. }
    );
    let mut r = run_op(req, server, &user, admin, now);
    if shows_chats {
        if let Ok(v) = r.as_mut() {
            crate::secrets::mask_reply(v);
        }
    }
    (r, Some(user))
}

/// What an operation needs of the account asking.
enum Need {
    /// Any logged-in account (its own things, or filtered).
    Login,
    /// A hub admin: machines, settings, the hub.
    Admin,
    /// This far with each of these spaces.
    Spaces(Vec<String>, crate::state::Level),
}

fn need(op: &Op) -> Need {
    use crate::state::Level::{Manage, Owner, Use, View};
    let one = |n: &String, l| Need::Spaces(vec![n.clone()], l);
    match op {
        Op::WebConfig
        | Op::Login { .. }
        | Op::Logout
        | Op::Whoami
        | Op::Overview
        | Op::SessionList
        | Op::SessionEnd { .. }
        | Op::SessionEndOthers
        | Op::ChatUnlock { .. }
        | Op::AskList { .. }
        | Op::AskDecide { .. }
        | Op::AccountNames
        | Op::Account
        | Op::AccountPassword { .. }
        | Op::AccountTotpBegin { .. }
        | Op::AccountTotpFinish { .. }
        | Op::AccountRename { .. }
        | Op::LangSet { .. }
        | Op::PasskeyBegin { .. }
        | Op::PasskeyLogin { .. }
        | Op::PasskeyAdd { .. }
        | Op::PasskeyRm { .. } => Need::Login,
        Op::SpaceNew { .. }
        | Op::SpaceConnect { .. }
        | Op::HostScan { .. }
        | Op::HostAdd { .. }
        | Op::HostRm { .. }
        | Op::HostBlock { .. }
        | Op::HostUnblock { .. }
        | Op::HostPubkey { .. }
        | Op::HostCheck { .. }
        | Op::HostRescan { .. }
        | Op::HostRescanConfirm { .. }
        | Op::HostMoveScan { .. }
        | Op::HostMove { .. }
        | Op::HostRename { .. }
        | Op::HostSetup { .. }
        | Op::ConfigShow
        | Op::ConfigSet { .. }
        | Op::TailnetPeers
        | Op::TailscaleShow
        | Op::TailscaleInstall { .. }
        | Op::TailscaleUp { .. }
        | Op::TailscaleWeb { .. }
        | Op::NotifyShow
        | Op::NotifySet { .. }
        | Op::NotifyTest
        | Op::UpdateCheck { .. }
        | Op::Update { .. }
        | Op::CodexShow
        | Op::CodexInstall { .. }
        | Op::ProgramShow { .. }
        | Op::ProgramInstall { .. }
        | Op::ClaudeShow
        | Op::ClaudeInstall { .. }
        | Op::AntigravityShow
        | Op::AntigravityInstall { .. }
        | Op::CaShow
        | Op::CaRecovery { .. }
        | Op::HostDropKey { .. }
        | Op::HostOpenFrom { .. }
        | Op::SecretAll => Need::Admin,
        Op::SecretList { name } => one(name, View),
        Op::SecretSet { name, .. } | Op::SecretRm { name, .. } => one(name, Manage),
        Op::ChatFeed { name, .. }
        | Op::ChatExport { name, .. }
        | Op::ChatCommands { name }
        | Op::SpaceScreen { name, .. }
        | Op::ChatList { name }
        | Op::MailList { name }
        | Op::ChatPicture { name, .. }
        | Op::CodexChats { name, .. }
        | Op::CodexFeed { name, .. }
        | Op::CodexModels { name, .. }
        | Op::CodexRemote { name }
        | Op::Activity { name, .. } => one(name, View),
        Op::ChatSend { name, .. }
        | Op::ChatKey { name, .. }
        | Op::ChatUpload { name, .. }
        | Op::ChatOpen { name, .. }
        | Op::ChatStop { name, .. }
        | Op::CodexNew { name, .. }
        | Op::CodexSend { name, .. }
        | Op::CodexUpload { name, .. }
        | Op::CodexStop { name, .. }
        | Op::CodexResume { name, .. }
        | Op::CodexUnqueue { name, .. }
        | Op::CodexAnswer { name, .. }
        | Op::CodexRename { name, .. }
        | Op::SpaceSend { name, .. }
        | Op::SpaceRootOff { name, .. } => one(name, Use),
        Op::SpaceAccess { name, access, .. } => one(
            name,
            if *access == crate::state::Access::Readonly {
                Use
            } else {
                Manage
            },
        ),
        Op::AgentAutoAllow { name, allow, .. } => {
            one(name, if allow.is_ask() { Use } else { Manage })
        }
        Op::SpaceControl { names, .. } => Need::Spaces(names.clone(), Use),
        Op::ChatMove { name, to, .. } => Need::Spaces(vec![name.clone(), to.clone()], Manage),
        Op::ChatImport { name, .. } => one(name, Use),
        Op::SpaceRm { name, .. }
        | Op::LoginStart { name, .. }
        | Op::LoginFinish { name, .. }
        | Op::LoginCancel { name, .. }
        | Op::LoginScreen { name, .. }
        | Op::LoginSend { name, .. }
        | Op::LoginApiKey { name, .. }
        | Op::AgentAdd { name, .. }
        | Op::AgentRm { name, .. }
        | Op::SpaceRoot { name, .. }
        | Op::SpaceRemote { name, .. }
        | Op::SpaceShareChats { name, .. }
        | Op::AgentRename { name, .. }
        | Op::SpaceMail { name, .. }
        | Op::CodexRemoteSet { name, .. }
        | Op::AntigravityRemoteSet { name, .. }
        | Op::AntigravityName { name, .. }
        | Op::CodexPair { name, .. }
        | Op::CodexDevices { name }
        | Op::CodexUnpair { name, .. }
        | Op::ChatRm { name, .. }
        | Op::CodexArchive { name, .. }
        | Op::CodexUnarchive { name, .. }
        | Op::CodexDelete { name, .. }
        | Op::SpaceShare { name, .. } => one(name, Manage),
        Op::SpaceRename { old, .. } => one(old, Manage),
        Op::SpaceDisconnect { name, .. } => one(name, Manage),
        Op::SpaceOwner { name, .. } => one(name, Owner),
    }
}

/// Refuses what the account may not do. Hub admins may do everything.
fn authorize(op: &Op, user: &str, admin: bool) -> Result<()> {
    if admin {
        return Ok(());
    }
    match need(op) {
        Need::Login => Ok(()),
        Need::Admin => bail!("only a hub admin may do that"),
        Need::Spaces(names, want) => {
            let (_, state) = ctx::read_only()?;
            for n in &names {
                let has = state.spaces.get(n).and_then(|s| s.level(user, false));
                match has {
                    None => bail!("no space named {n}"),
                    Some(l) if l < want => bail!(
                        "you may {} {n}; that needs {want}",
                        match l {
                            crate::state::Level::View => "only view",
                            crate::state::Level::Use => "only use",
                            _ => "only manage",
                        }
                    ),
                    Some(_) => {}
                }
            }
            Ok(())
        }
    }
}

/// Client side, used by the web process.
pub fn call(req: &Request) -> Result<Response> {
    let mut conn = UnixStream::connect(paths::API_SOCKET)
        .context("the blackthorn API is not running (systemctl status blackthorn-api)")?;
    conn.set_read_timeout(Some(Duration::from_secs(120)))?;
    serde_json::to_writer(&mut conn, req)?;
    conn.write_all(b"\n")?;
    let mut line = String::new();
    BufReader::new(conn).read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_step_up_codes_lock_the_account_for_a_while() {
        let server = Mutex::new(Server::default());
        let now = 1_800_000_000;
        for _ in 0..MAX_FAILURES {
            let e = check_step_up(&server, "nobody", "123456", now).unwrap_err();
            assert!(!e.to_string().contains("too many"), "{e}");
        }
        let e = check_step_up(&server, "nobody", "123456", now + 60).unwrap_err();
        assert!(e.to_string().contains("too many wrong codes"), "{e}");
        // Another account is not held up; the lock ends.
        let e = check_step_up(&server, "other", "123456", now).unwrap_err();
        assert!(!e.to_string().contains("too many"), "{e}");
        let e = check_step_up(&server, "nobody", "123456", now + LOCKOUT + 61).unwrap_err();
        assert!(!e.to_string().contains("too many"), "{e}");
    }

    #[test]
    fn ops_classified() {
        assert!(!Op::Overview.changes_state());
        assert!(Op::HostUnblock { name: "x".into() }.changes_state());
        assert!(Op::Logout.changes_state());
        let rm = Op::HostRm {
            name: "x".into(),
            code: "123456".into(),
        };
        assert_eq!(rm.step_up_code(), Some("123456"));
        assert_eq!(rm.name(), "host_rm");
        assert!(Op::HostBlock {
            name: "x".into(),
            duration: None,
            reason: None
        }
        .step_up_code()
        .is_none());
    }

    #[test]
    fn request_wire_format() {
        let r: Request = serde_json::from_str(
            r#"{"token":"t","csrf":"c","client":"100.64.0.2","op":{"op":"space_control","action":"restart","names":["fig-claude"]}}"#,
        )
        .unwrap();
        assert!(matches!(
            r.op,
            Op::SpaceControl {
                action: Action::Restart,
                ..
            }
        ));
    }
}
