//! One of every operation, for the tests that check each is listed where it must be.

use super::*;

/// One example of every operation, for the test that the CLI offers each.
/// The match below has no wildcard: adding an operation fails to compile
/// until it is listed here too.
#[cfg(test)]
pub fn all_op_names() -> Vec<String> {
    let s = String::new;
    let all = vec![
        Op::WebConfig,
        Op::Login {
            user: s(),
            password: s(),
            code: s(),
            chat: false,
        },
        Op::Logout,
        Op::Whoami,
        Op::Overview,
        Op::SessionList,
        Op::SpaceShare {
            name: s(),
            account: s(),
            level: None,
            code: s(),
        },
        Op::SpaceOwner {
            name: s(),
            account: None,
            code: s(),
        },
        Op::AccountNames,
        Op::SessionEnd { id: s() },
        Op::SessionEndOthers,
        Op::ChatUnlock {
            password: s(),
            code: s(),
        },
        Op::ChatFeed {
            name: s(),
            id: s(),
            from: None,
            before: None,
        },
        Op::ChatExport {
            name: s(),
            agent: None,
            id: s(),
            bridged: false,
        },
        Op::ChatMove {
            name: s(),
            agent: None,
            id: s(),
            bridged: false,
            to: s(),
        },
        Op::ChatImport {
            name: s(),
            filename: s(),
            data: s(),
        },
        Op::ChatCommands { name: s() },
        Op::ChatSend {
            name: s(),
            id: s(),
            text: s(),
        },
        Op::ChatKey {
            name: s(),
            id: s(),
            key: s(),
        },
        Op::ChatUpload {
            name: s(),
            id: s(),
            filename: s(),
            data: s(),
        },
        Op::SpaceNew {
            space: NewSpace::default(),
            code: s(),
        },
        Op::SpaceRm {
            name: s(),
            purge: false,
            purge_data: false,
            code: s(),
        },
        Op::SpaceRename {
            old: s(),
            new: s(),
            rc_name: None,
            code: s(),
        },
        Op::SpaceControl {
            action: Action::Start,
            names: vec![],
            agent: None,
        },
        Op::SpaceScreen {
            name: s(),
            agent: None,
        },
        Op::SpaceSend {
            name: s(),
            agent: None,
            text: None,
            key: None,
            enter: false,
        },
        Op::LoginStart {
            name: s(),
            agent: None,
        },
        Op::LoginFinish {
            name: s(),
            agent: None,
            code: s(),
        },
        Op::LoginCancel {
            name: s(),
            agent: None,
        },
        Op::LoginScreen {
            name: s(),
            agent: None,
        },
        Op::LoginSend {
            name: s(),
            agent: None,
            text: None,
            key: None,
            enter: false,
        },
        Op::AgentAdd {
            name: s(),
            agent: s(),
            code: s(),
            account: None,
        },
        Op::AgentRm {
            name: s(),
            agent: s(),
            purge: false,
            code: s(),
        },
        Op::SpaceConnect {
            name: s(),
            host: s(),
            access: Default::default(),
            code: s(),
        },
        Op::SpaceDisconnect {
            name: s(),
            host: s(),
        },
        Op::HostScan {
            target: s(),
            port: 22,
        },
        Op::HostAdd {
            name: s(),
            target: s(),
            port: 22,
            keys: vec![],
            code: s(),
        },
        Op::HostRm {
            name: s(),
            code: s(),
        },
        Op::HostBlock {
            name: s(),
            duration: None,
            reason: None,
        },
        Op::HostUnblock { name: s() },
        Op::HostPubkey { name: s() },
        Op::HostCheck { name: s() },
        Op::HostRescan { name: s() },
        Op::HostRescanConfirm {
            name: s(),
            keys: vec![],
            code: s(),
        },
        Op::HostMoveScan {
            name: s(),
            target: s(),
            port: 22,
        },
        Op::HostMove {
            name: s(),
            target: s(),
            port: 22,
            keys: vec![],
            new_keys: false,
            code: s(),
        },
        Op::ConfigShow,
        Op::ConfigSet {
            changes: vec![],
            code: s(),
        },
        Op::TailnetPeers,
        Op::TailscaleShow,
        Op::TailscaleInstall { code: s() },
        Op::TailscaleUp { code: s() },
        Op::TailscaleWeb {
            on: true,
            code: s(),
        },
        Op::ChatList { name: s() },
        Op::MailList { name: s() },
        Op::SpaceMail {
            name: s(),
            on: true,
            code: s(),
        },
        Op::ChatOpen {
            name: s(),
            id: None,
            title: None,
            agent: None,
        },
        Op::SpaceRoot {
            name: s(),
            host: None,
            duration: s(),
            take: false,
            code: s(),
        },
        Op::SpaceRootOff {
            name: s(),
            host: None,
        },
        Op::AskList { all: false },
        Op::AskDecide {
            id: s(),
            approve: false,
            reason: s(),
        },
        Op::SpaceAccess {
            name: s(),
            host: None,
            access: Default::default(),
            code: s(),
        },
        Op::HostSetup {
            name: s(),
            code: s(),
        },
        Op::Activity {
            name: s(),
            limit: 0,
        },
        Op::HostRename {
            old: s(),
            new: s(),
            code: s(),
        },
        Op::AccountRename {
            new: s(),
            code: s(),
        },
        Op::LangSet { lang: s() },
        Op::NotifyShow,
        Op::NotifySet {
            url: s(),
            token: None,
            code: s(),
        },
        Op::NotifyTest,
        Op::PasskeyBegin { purpose: s() },
        Op::PasskeyLogin {
            answer: Default::default(),
        },
        Op::PasskeyAdd {
            name: s(),
            answer: Default::default(),
            code: s(),
        },
        Op::PasskeyRm { id: s(), code: s() },
        Op::ChatRm { name: s(), id: s() },
        Op::ChatStop { name: s(), id: s() },
        Op::SpaceRemote {
            name: s(),
            on: true,
        },
        Op::AgentRename {
            name: s(),
            agent: s(),
            to: s(),
            code: s(),
        },
        Op::SpaceShareChats {
            name: s(),
            on: true,
            code: s(),
        },
        Op::CodexRemote { name: s() },
        Op::CodexRemoteSet {
            name: s(),
            on: true,
        },
        Op::AgentAutoAllow {
            name: s(),
            agent: None,
            allow: Default::default(),
            code: s(),
        },
        Op::AntigravityRemoteSet {
            name: s(),
            on: true,
        },
        Op::AntigravityName {
            name: s(),
            app_name: s(),
            code: s(),
        },
        Op::CodexPair {
            name: s(),
            code: s(),
        },
        Op::CodexDevices { name: s() },
        Op::CodexUnpair {
            name: s(),
            device: s(),
        },
        Op::UpdateCheck { refresh: false },
        Op::Update { code: s() },
        Op::LoginApiKey {
            name: s(),
            agent: None,
            key: s(),
        },
        Op::CodexShow,
        Op::CodexInstall { code: s() },
        Op::ProgramShow { agent: s() },
        Op::ProgramInstall {
            agent: s(),
            code: s(),
        },
        Op::ClaudeShow,
        Op::ClaudeInstall { code: s() },
        Op::AntigravityShow,
        Op::AntigravityInstall { code: s() },
        Op::SecretList { name: s() },
        Op::SecretAll,
        Op::SecretSet {
            name: s(),
            secret: s(),
            value: s(),
            options: Default::default(),
            code: s(),
        },
        Op::SecretRm {
            name: s(),
            secret: s(),
            code: s(),
        },
        Op::CaShow,
        Op::CaRecovery {
            replace: false,
            code: s(),
        },
        Op::HostDropKey {
            name: s(),
            code: s(),
        },
        Op::HostOpenFrom {
            name: s(),
            open: false,
            code: s(),
        },
        Op::CodexChats {
            name: s(),
            agent: None,
            archived: false,
        },
        Op::CodexFeed {
            name: s(),
            agent: None,
            id: s(),
            since: 0,
            turns: 0,
        },
        Op::CodexNew {
            name: s(),
            agent: None,
            text: s(),
            with: Default::default(),
            title: s(),
        },
        Op::CodexSend {
            name: s(),
            agent: None,
            id: s(),
            text: s(),
            with: Default::default(),
        },
        Op::CodexUpload {
            name: s(),
            agent: None,
            filename: s(),
            data: s(),
        },
        Op::CodexModels {
            name: s(),
            agent: None,
        },
        Op::CodexStop {
            name: s(),
            agent: None,
            id: s(),
        },
        Op::CodexResume {
            name: s(),
            agent: None,
            id: s(),
        },
        Op::CodexUnqueue {
            name: s(),
            agent: None,
            id: s(),
            key: 0,
        },
        Op::ChatPicture {
            name: s(),
            agent: s(),
            file: s(),
        },
        Op::CodexAnswer {
            name: s(),
            agent: None,
            id: s(),
            ask: 0,
            decision: s(),
            answers: Default::default(),
        },
        Op::CodexRename {
            name: s(),
            agent: None,
            id: s(),
            title: s(),
        },
        Op::CodexArchive {
            name: s(),
            agent: None,
            id: s(),
        },
        Op::CodexUnarchive {
            name: s(),
            agent: None,
            id: s(),
        },
        Op::CodexDelete {
            name: s(),
            agent: None,
            id: s(),
        },
        Op::Account,
        Op::AccountPassword {
            current: s(),
            new: s(),
            code: s(),
        },
        Op::AccountTotpBegin { code: s() },
        Op::AccountTotpFinish { code: s() },
    ];
    for op in &all {
        match op {
            Op::WebConfig
            | Op::Login { .. }
            | Op::Logout
            | Op::Whoami
            | Op::Overview
            | Op::SessionList
            | Op::SpaceShare { .. }
            | Op::SpaceOwner { .. }
            | Op::AccountNames
            | Op::SessionEnd { .. }
            | Op::SessionEndOthers
            | Op::ChatUnlock { .. }
            | Op::ChatFeed { .. }
            | Op::ChatExport { .. }
            | Op::ChatMove { .. }
            | Op::ChatImport { .. }
            | Op::ChatCommands { .. }
            | Op::ChatSend { .. }
            | Op::ChatKey { .. }
            | Op::ChatUpload { .. }
            | Op::SpaceNew { .. }
            | Op::SpaceRm { .. }
            | Op::SpaceRename { .. }
            | Op::SpaceControl { .. }
            | Op::SpaceRoot { .. }
            | Op::SpaceRootOff { .. }
            | Op::AskList { .. }
            | Op::AskDecide { .. }
            | Op::SpaceAccess { .. }
            | Op::HostSetup { .. }
            | Op::Activity { .. }
            | Op::SpaceScreen { .. }
            | Op::SpaceSend { .. }
            | Op::LoginStart { .. }
            | Op::LoginFinish { .. }
            | Op::LoginCancel { .. }
            | Op::LoginScreen { .. }
            | Op::LoginSend { .. }
            | Op::AgentAdd { .. }
            | Op::AgentRm { .. }
            | Op::SpaceConnect { .. }
            | Op::SpaceDisconnect { .. }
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
            | Op::ConfigShow
            | Op::ConfigSet { .. }
            | Op::TailnetPeers
            | Op::TailscaleShow
            | Op::TailscaleInstall { .. }
            | Op::TailscaleUp { .. }
            | Op::TailscaleWeb { .. }
            | Op::ChatList { .. }
            | Op::MailList { .. }
            | Op::SpaceMail { .. }
            | Op::ChatRm { .. }
            | Op::ChatStop { .. }
            | Op::SpaceRemote { .. }
            | Op::SpaceShareChats { .. }
            | Op::AgentRename { .. }
            | Op::UpdateCheck { .. }
            | Op::Update { .. }
            | Op::LoginApiKey { .. }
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
            | Op::SecretList { .. }
            | Op::SecretAll
            | Op::SecretSet { .. }
            | Op::SecretRm { .. }
            | Op::CodexChats { .. }
            | Op::CodexFeed { .. }
            | Op::CodexNew { .. }
            | Op::CodexSend { .. }
            | Op::CodexUpload { .. }
            | Op::CodexModels { .. }
            | Op::CodexStop { .. }
            | Op::CodexResume { .. }
            | Op::CodexUnqueue { .. }
            | Op::ChatPicture { .. }
            | Op::CodexAnswer { .. }
            | Op::CodexRename { .. }
            | Op::CodexArchive { .. }
            | Op::CodexUnarchive { .. }
            | Op::CodexDelete { .. }
            | Op::CodexRemote { .. }
            | Op::CodexRemoteSet { .. }
            | Op::AgentAutoAllow { .. }
            | Op::AntigravityRemoteSet { .. }
            | Op::AntigravityName { .. }
            | Op::CodexPair { .. }
            | Op::CodexDevices { .. }
            | Op::CodexUnpair { .. }
            | Op::Account
            | Op::AccountPassword { .. }
            | Op::AccountTotpBegin { .. }
            | Op::AccountTotpFinish { .. }
            | Op::ChatOpen { .. }
            | Op::HostRename { .. }
            | Op::AccountRename { .. }
            | Op::LangSet { .. }
            | Op::NotifyShow
            | Op::NotifySet { .. }
            | Op::NotifyTest
            | Op::PasskeyBegin { .. }
            | Op::PasskeyLogin { .. }
            | Op::PasskeyAdd { .. }
            | Op::PasskeyRm { .. } => {}
        }
    }
    all.iter().map(Op::name).collect()
}
