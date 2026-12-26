//! What each operation does, once it is allowed.

use super::*;

pub(super) fn run_op(
    req: Request,
    server: &Mutex<Server>,
    user: &str,
    admin: bool,
    now: u64,
) -> Result<serde_json::Value> {
    let client = req.client;
    match req.op {
        Op::WebConfig | Op::Login { .. } => unreachable!("handled before"),
        Op::Logout => {
            if let Some(t) = &req.token {
                let mut s = server.lock().expect("lock");
                s.sessions.remove(&token_key(t));
                s.save(now, true);
            }
            json(())
        }
        Op::ChatFeed {
            name,
            id,
            from,
            before,
        } => {
            let mut f = crate::chat::feed(&name, &id, from, before)?;
            let (_, st) = ctx::read_only()?;
            let sp = st.space(&name)?;
            f.level = sp.level(user, admin);
            if f.level >= Some(crate::state::Level::Manage) {
                f.asks = crate::asks::list()
                    .into_iter()
                    .filter(|a| a.key == sp.key && a.waiting())
                    .collect();
            }
            json(f)
        }
        Op::AskList { all } => {
            let (_, st) = ctx::read_only()?;
            let may = |a: &crate::asks::Ask| {
                st.space_by_key(&a.key)
                    .is_some_and(|(_, s)| s.level(user, admin) >= Some(crate::state::Level::Manage))
                    || admin
            };
            json(
                crate::asks::list()
                    .into_iter()
                    .filter(|a| (all || a.waiting()) && may(a))
                    .take(if all { 100 } else { usize::MAX })
                    .collect::<Vec<_>>(),
            )
        }
        Op::AskDecide {
            id,
            approve,
            reason,
        } => {
            let a = crate::asks::get(&id).with_context(|| format!("no ask {id}"))?;
            let (_, st) = ctx::read_only()?;
            let ok = admin
                || st.space_by_key(&a.key).is_some_and(|(_, s)| {
                    s.level(user, admin) >= Some(crate::state::Level::Manage)
                });
            if !ok {
                bail!(
                    "only who may manage {} decides on its root commands",
                    a.space
                );
            }
            json(crate::asks::decide(&id, approve, user, &reason)?)
        }
        Op::ChatCommands { name } => json(crate::chat::commands(&name)?),
        Op::ChatMove {
            name,
            agent,
            id,
            bridged,
            to,
        } => json(crate::migrate::chat_move(
            At::new(&name, agent.as_deref()),
            &id,
            bridged,
            &to,
            user,
        )?),
        Op::ChatImport {
            name,
            filename,
            data,
        } => {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data.trim())
                .context("the file did not arrive whole")?;
            json(crate::migrate::import(&name, &filename, &bytes, user)?)
        }
        Op::ChatPicture { name, agent, file } => {
            use base64::Engine as _;
            let data = crate::chat::picture(&name, &agent, &file)?;
            json(base64::engine::general_purpose::STANDARD.encode(data))
        }
        Op::ChatExport {
            name,
            agent,
            id,
            bridged,
        } => json(if bridged {
            crate::export::bridged(At::new(&name, agent.as_deref()), &id)?
        } else {
            crate::export::claude(&name, &id)?
        }),
        Op::CodexChats {
            name,
            agent,
            archived,
        } => json(crate::bridge::chats(
            At::new(&name, agent.as_deref()),
            archived,
        )?),
        Op::CodexFeed {
            name,
            agent,
            id,
            since,
            turns,
        } => {
            let turns = if turns == 0 { 30 } else { turns };
            let mut f = crate::bridge::feed(At::new(&name, agent.as_deref()), &id, since, turns)?;
            crate::bridge::latest_items(&mut f, turns);
            let (_, st) = ctx::read_only()?;
            f.level = st.space(&name)?.level(user, admin);
            json(f)
        }
        Op::CodexNew {
            name,
            agent,
            text,
            with,
            title,
        } => json(crate::bridge::new(
            At::new(&name, agent.as_deref()),
            &text,
            &with,
            &title,
            user,
        )?),
        Op::CodexSend {
            name,
            agent,
            id,
            text,
            with,
        } => json(crate::bridge::send(
            At::new(&name, agent.as_deref()),
            &id,
            &text,
            &with,
            user,
        )?),
        Op::CodexUpload {
            name,
            agent,
            filename,
            data,
        } => {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data.trim())
                .context("the file did not arrive whole")?;
            json(crate::bridge::upload(
                At::new(&name, agent.as_deref()),
                &filename,
                &bytes,
                user,
            )?)
        }
        Op::CodexModels { name, agent } => {
            json(crate::bridge::models(At::new(&name, agent.as_deref()))?)
        }
        Op::CodexStop { name, agent, id } => json(crate::bridge::stop(
            At::new(&name, agent.as_deref()),
            &id,
            user,
        )?),
        Op::CodexResume { name, agent, id } => json(crate::bridge::resume(
            At::new(&name, agent.as_deref()),
            &id,
            user,
        )?),
        Op::CodexUnqueue {
            name,
            agent,
            id,
            key,
        } => json(crate::bridge::unqueue(
            At::new(&name, agent.as_deref()),
            &id,
            key,
            user,
        )?),
        Op::CodexAnswer {
            name,
            agent,
            id,
            ask,
            decision,
            answers,
        } => json(crate::bridge::answer(
            At::new(&name, agent.as_deref()),
            &id,
            ask,
            &decision,
            &answers,
            user,
        )?),
        Op::CodexRename {
            name,
            agent,
            id,
            title,
        } => json(crate::bridge::rename(
            At::new(&name, agent.as_deref()),
            &id,
            &title,
        )?),
        Op::CodexArchive { name, agent, id } => json(crate::bridge::archive(
            At::new(&name, agent.as_deref()),
            &id,
        )?),
        Op::CodexUnarchive { name, agent, id } => json(crate::bridge::unarchive(
            At::new(&name, agent.as_deref()),
            &id,
        )?),
        Op::CodexDelete { name, agent, id } => json(crate::bridge::delete(
            At::new(&name, agent.as_deref()),
            &id,
            user,
        )?),
        Op::CodexRemote { name } => json(crate::codex::remote(At::new(&name, Some(CODEX)))?),
        Op::CodexRemoteSet { name, on } => json(ops::space_set_codex_remote(&name, on, user)?),
        Op::AgentAutoAllow {
            name, agent, allow, ..
        } => json(ops::space_set_auto_allow(
            &name,
            agent.as_deref(),
            allow,
            user,
        )?),
        Op::AntigravityRemoteSet { name, on } => {
            json(ops::space_set_antigravity_remote(&name, on, user)?)
        }
        Op::AntigravityName { name, app_name, .. } => {
            json(ops::space_set_antigravity_name(&name, &app_name, user)?)
        }
        Op::CodexPair { name, .. } => json(crate::codex::pair(At::new(&name, Some(CODEX)), user)?),
        Op::CodexDevices { name } => json(crate::codex::devices(At::new(&name, Some(CODEX)))?),
        Op::CodexUnpair { name, device } => json(crate::codex::unpair(
            At::new(&name, Some(CODEX)),
            &device,
            user,
        )?),
        Op::ChatSend { name, id, text } => json(crate::chat::send(&name, &id, &text, user)?),
        Op::ChatKey { name, id, key } => json(crate::chat::key(&name, &id, &key, user)?),
        Op::ChatUpload {
            name,
            id,
            filename,
            data,
        } => {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data.trim())
                .context("the file did not arrive whole")?;
            json(crate::chat::upload(&name, &id, &filename, &bytes, user)?)
        }
        Op::SessionList => {
            let mut s = server.lock().expect("lock");
            json(session_list(
                &mut s,
                user,
                req.token.as_deref(),
                req.chat.as_deref(),
                now,
            ))
        }
        Op::SessionEnd { id } => {
            let mut s = server.lock().expect("lock");
            let before = s.sessions.len() + s.unlocks.len();
            s.sessions.retain(|_, x| !(x.user == user && x.id == id));
            s.unlocks.retain(|_, x| !(x.user == user && x.id == id));
            if s.sessions.len() + s.unlocks.len() == before {
                bail!("no such login (it may have ended already)");
            }
            s.save(now, true);
            json(())
        }
        Op::SessionEndOthers => {
            end_other_sessions(server, user, req.token.as_deref(), req.chat.as_deref());
            json(())
        }
        Op::ChatUnlock {
            ref password,
            ref code,
        } => {
            check_password_and_code(server, user, password, code, req.client, now)?;
            let mut s = server.lock().expect("lock");
            let (token, life) = new_unlock(&mut s, user, now, &req);
            json(serde_json::json!({ "token": token, "max_age": life }))
        }
        Op::Whoami => {
            let s = server.lock().expect("lock");
            let mine = req
                .token
                .as_deref()
                .and_then(|t| s.sessions.get(&token_key(t)));
            let csrf = mine.map(|x| x.csrf.clone());
            let session = mine.map(|x| x.id.clone());
            let chat = req
                .chat
                .as_deref()
                .and_then(|t| s.unlocks.get(&token_key(t)))
                .is_some_and(|x| x.user == user);
            drop(s);
            // Whether this account can step up with a passkey.
            let passkey = ctx::read_only().is_ok_and(|(c, _)| c.web.https())
                && Users::load(Path::new(paths::WEB_USERS_FILE))
                    .is_ok_and(|u| u.users.get(user).is_some_and(|x| !x.passkeys.is_empty()));
            json(serde_json::json!({
                "user": user, "csrf": csrf, "passkey": passkey, "session": session, "chat": chat,
                "admin": admin,
                "lang": crate::i18n::account_lang(user),
                "lang_default": ctx::read_only().map(|(c, _)| c.web.language).unwrap_or_default(),
            }))
        }
        Op::Overview => {
            let (cfg, _) = ctx::read_only()?;
            // Read again once the binary changes (Claude Code updated).
            let stamp = std::fs::metadata(&cfg.claude_bin)
                .and_then(|m| m.modified())
                .ok();
            let cached = {
                let s = server.lock().expect("lock");
                s.claude_version
                    .clone()
                    .filter(|(t, at, _)| now - t < 300 && *at == stamp)
                    .map(|(_, _, v)| v)
            };
            let mut o = ops::overview(false)?;
            see_only_yours(&mut o, user, admin)?;
            o.hub.claude_version = match cached {
                Some(v) => v,
                None => {
                    let v = ops::claude_version(&cfg);
                    server.lock().expect("lock").claude_version = Some((now, stamp, v.clone()));
                    v
                }
            };
            json(o)
        }
        Op::SpaceNew { mut space, .. } => {
            space.owner = Some(user.to_string());
            json(ops::space_new(space)?)
        }
        Op::SpaceShare {
            name,
            account,
            level,
            ..
        } => json(ops::space_share(&name, &account, level)?),
        Op::SpaceOwner { name, account, .. } => json(ops::space_owner(&name, account.as_deref())?),
        Op::AccountNames => json(
            Users::load(Path::new(paths::WEB_USERS_FILE))?
                .users
                .into_keys()
                .collect::<Vec<_>>(),
        ),
        Op::SpaceRm {
            name,
            purge,
            purge_data,
            ..
        } => json(ops::space_rm(&name, purge, purge_data)?),
        Op::SpaceRename {
            old, new, rc_name, ..
        } => json(ops::space_rename(
            &old,
            &new,
            rc_name.filter(|r| !r.is_empty()),
        )?),
        Op::SpaceControl {
            action,
            names,
            agent,
        } => {
            if names.is_empty() {
                bail!("name a space");
            }
            json(ops::space_control(action, &names, agent.as_deref())?)
        }
        Op::SpaceScreen { name, agent } => json(ops::space_screen(&name, agent.as_deref())?),
        Op::SpaceSend {
            name,
            agent,
            text,
            key,
            enter,
        } => {
            ops::space_send(
                &name,
                agent.as_deref(),
                text.as_deref(),
                key.as_deref(),
                enter,
            )?;
            // Typed on the space's terminal: recorded like a chat message.
            if let Ok((_, st)) = ctx::read_only() {
                if let Ok(sp) = st.space(&name) {
                    let what = match (&text, &key) {
                        (Some(t), _) if !t.is_empty() => t.clone(),
                        (_, Some(k)) => format!("[{k}]"),
                        _ => "[Enter]".into(),
                    };
                    let _ = crate::activity::record(&sp.key, "terminal", user, &what, "");
                }
            }
            json(())
        }
        Op::LoginStart { name, agent } => json(ops::login_start(&name, agent.as_deref())?),
        Op::LoginScreen { name, agent } => json(ops::login_screen(&name, agent.as_deref())?),
        Op::LoginSend {
            name,
            agent,
            text,
            key,
            enter,
        } => {
            ops::login_send(
                &name,
                agent.as_deref(),
                text.as_deref(),
                key.as_deref(),
                enter,
            )?;
            json(())
        }
        Op::LoginFinish { name, agent, code } => {
            json(ops::login_finish(&name, agent.as_deref(), &code)?)
        }
        Op::AgentAdd {
            name,
            agent,
            account,
            ..
        } => json(ops::agent_add(&name, &agent, account.as_deref())?),
        Op::AgentRm {
            name, agent, purge, ..
        } => json(ops::agent_rm(&name, &agent, purge)?),
        Op::LoginApiKey { name, agent, key } => {
            json(ops::login_api_key(&name, agent.as_deref(), &key)?)
        }
        Op::CodexShow => json(ops::codex_view()?),
        Op::ProgramShow { agent } => json(ops::program_view(ops::installer_of(&agent)?)?),
        Op::ProgramInstall { agent, .. } => json(ops::program_install(ops::installer_of(&agent)?)?),
        Op::ClaudeShow => json(ops::claude_view()?),
        Op::AntigravityShow => json(ops::antigravity_view()?),
        Op::CaShow => json(crate::ca::status()?),
        Op::SecretList { name } => {
            let (_, st) = ctx::read_only()?;
            st.space(&name)?;
            json(crate::secrets::list(&st, Some(&name), now))
        }
        Op::SecretAll => {
            let (_, st) = ctx::read_only()?;
            json(crate::secrets::list(&st, None, now))
        }
        Op::SecretSet {
            name,
            secret,
            value,
            options,
            ..
        } => json(crate::secrets::set(
            &name,
            secret.trim(),
            value.trim_end_matches(['\r', '\n']).as_bytes(),
            &options,
            user,
        )?),
        Op::SecretRm { name, secret, .. } => json(crate::secrets::remove(&name, &secret, user)?),
        Op::CaRecovery { replace, .. } => json(crate::ca::make_recovery(replace)?),
        Op::HostDropKey { name, .. } => json(crate::ca::drop_key(&name)?),
        Op::HostOpenFrom { name, open, .. } => json(ops::host_open_from(&name, open)?),
        Op::CodexInstall { .. } => json(ops::codex_install()?),
        Op::ClaudeInstall { .. } => json(ops::claude_install()?),
        Op::AntigravityInstall { .. } => json(ops::antigravity_install()?),
        Op::LoginCancel { name, agent } => {
            let (_, state) = ctx::read_only()?;
            ops::login_cancel(&state.space(&name)?.pick(agent.as_deref())?.key);
            json(())
        }
        Op::SpaceConnect {
            name, host, access, ..
        } => json(ops::space_connect(&name, &host, Some(access))?),
        Op::SpaceDisconnect { name, host } => json(ops::space_disconnect(&name, &host)?),
        Op::HostScan { target, port } => json(ops::host_scan(&target, port, client)?),
        Op::HostAdd {
            name,
            target,
            port,
            keys,
            ..
        } => json(ops::host_add(&name, &target, port, &keys, client)?),
        Op::HostRm { name, .. } => json(ops::host_rm(&name)?),
        Op::HostBlock {
            name,
            duration,
            reason,
        } => {
            let secs = match duration.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(d) => Some(ops::parse_duration(d)?),
            };
            json(ops::host_block(&name, secs, reason)?)
        }
        Op::HostUnblock { name } => json(ops::host_unblock(&name)?),
        Op::HostPubkey { name } => json(ops::host_pubkey(&name)?),
        Op::HostCheck { name } => json(ops::host_check(&name)?),
        Op::HostRescan { name } => json(ops::host_rescan(&name)?),
        Op::HostRescanConfirm { name, keys, .. } => json(ops::host_rescan_confirm(&name, &keys)?),
        Op::HostMoveScan { name, target, port } => {
            json(ops::host_move_scan(&name, &target, port, client)?)
        }
        Op::HostMove {
            name,
            target,
            port,
            keys,
            new_keys,
            ..
        } => json(ops::host_move(
            &name, &target, port, &keys, new_keys, client,
        )?),
        Op::ConfigShow => json(ops::config_show()?),
        Op::TailnetPeers => json(ops::tailnet_peers()),
        Op::TailscaleShow => json(ops::tailscale_view()),
        Op::TailscaleInstall { .. } => json(ops::tailscale_install()?),
        Op::TailscaleUp { .. } => json(ops::tailscale_up()?),
        Op::TailscaleWeb { on, .. } => json(ops::tailscale_web(on)?),
        Op::ChatList { name } => json(ops::chat_list(&name)?),
        Op::MailList { name } => json(ops::mail_list(&name)?),
        Op::SpaceMail { name, on, .. } => json(ops::space_set_mail(&name, on)?),
        Op::ChatOpen {
            name,
            id,
            title,
            agent,
        } => json(ops::chat_open(
            &name,
            id.as_deref(),
            title.as_deref(),
            agent.as_deref(),
        )?),
        Op::SpaceRoot {
            name,
            host,
            duration,
            take,
            ..
        } => {
            let root = ops::parse_root(&duration)?;
            if root.is_none() {
                bail!("say for how long, or forever");
            }
            json(ops::space_root(&name, host.as_deref(), root, take)?)
        }
        Op::SpaceRootOff { name, host } => {
            json(ops::space_root(&name, host.as_deref(), None, false)?)
        }
        Op::SpaceAccess {
            name, host, access, ..
        } => json(ops::space_login(&name, host.as_deref(), access)?),
        Op::HostSetup { name, .. } => json(crate::logins::setup(&name, true)?),
        Op::Activity { name, limit } => json(crate::activity::list(&name, limit.min(500))?),
        Op::HostRename { old, new, .. } => json(ops::host_rename(&old, &new)?),
        Op::AccountRename { new, .. } => {
            crate::web_cmd::rename_account(user, &new)?;
            let mut s = server.lock().expect("lock");
            let srv = &mut *s;
            for sess in srv.sessions.values_mut().chain(srv.unlocks.values_mut()) {
                if sess.user == user {
                    sess.user = new.clone();
                }
            }
            s.save(now, true);
            if let Some(p) = s.pending_totp.remove(user) {
                s.pending_totp.insert(new.clone(), p);
            }
            json(new)
        }
        Op::LangSet { lang } => {
            crate::i18n::set_account_lang(user, &lang, None)?;
            json(lang)
        }
        Op::NotifyShow => json(crate::notify::view()),
        Op::NotifySet { url, token, .. } => {
            crate::notify::set(&url, token.as_deref())?;
            json(crate::notify::view())
        }
        Op::NotifyTest => json(crate::notify::test()?),
        Op::PasskeyLogin { .. } => unreachable!("handled before"),
        Op::PasskeyBegin { purpose } => match purpose.as_str() {
            "register" | "step_up" => passkey_begin(server, &purpose, Some(user), now),
            _ => bail!("unknown passkey purpose"),
        },
        Op::PasskeyAdd { name, answer, .. } => {
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
                bail!("give the passkey a name of 1 to 60 characters, such as \"iPhone\" or \"YubiKey\"");
            }
            let ch = take_challenge(server, &answer, "register", Some(user), now)?;
            let (rp_id, origins) = site()?;
            let site = crate::webauthn::Site {
                rp_id: &rp_id,
                origins: &origins,
            };
            let pk = crate::webauthn::register(&answer, &ch, &site, name, now)?;
            let path = Path::new(paths::WEB_USERS_FILE);
            let _lock = Users::lock(path)?;
            let mut users = Users::load(path)?;
            if users
                .users
                .values()
                .any(|u| u.passkeys.iter().any(|p| p.id == pk.id))
            {
                bail!("this passkey is already registered");
            }
            let u = users.users.get_mut(user).context("account removed")?;
            if u.passkeys.len() >= 20 {
                bail!("an account holds at most 20 passkeys");
            }
            u.passkeys.push(pk);
            users.save(path)?;
            json(format!("passkey {name} added"))
        }
        Op::PasskeyRm { id, .. } => {
            let path = Path::new(paths::WEB_USERS_FILE);
            let _lock = Users::lock(path)?;
            let mut users = Users::load(path)?;
            let u = users.users.get_mut(user).context("account removed")?;
            let before = u.passkeys.len();
            u.passkeys.retain(|p| p.id != id);
            if u.passkeys.len() == before {
                bail!("no such passkey");
            }
            users.save(path)?;
            json("passkey removed")
        }
        Op::ChatRm { name, id } => json(ops::chat_rm(&name, &id)?),
        Op::ChatStop { name, id } => json(ops::chat_stop(&name, &id)?),
        Op::SpaceRemote { name, on } => json(ops::space_set_remote(&name, on)?),
        Op::AgentRename {
            name, agent, to, ..
        } => json(ops::agent_rename(&name, &agent, &to)?),
        Op::SpaceShareChats { name, on, .. } => json(ops::space_set_share_chats(&name, on)?),
        Op::UpdateCheck { refresh } => {
            let cached = {
                let s = server.lock().expect("lock");
                s.update.clone().filter(|(t, u)| {
                    let ttl = if u.error.is_some() { 600 } else { UPDATE_EVERY };
                    !refresh && now.saturating_sub(*t) < ttl
                })
            };
            let mut info = match cached {
                Some((_, u)) => u,
                None => {
                    let u = ops::update_check();
                    server.lock().expect("lock").update = Some((now, u.clone()));
                    u
                }
            };
            info.running = ops::update_running();
            json(info)
        }
        Op::Update { .. } => {
            let tag = ops::update_start()?;
            server.lock().expect("lock").update = None;
            json(tag)
        }
        Op::Account => {
            let users = Users::load(Path::new(paths::WEB_USERS_FILE))?;
            let u = users.users.get(user).context("account removed")?;
            let passkeys: Vec<serde_json::Value> = u
                .passkeys
                .iter()
                .map(|p| serde_json::json!({ "id": p.id, "name": p.name, "added": p.added }))
                .collect();
            let https = ctx::read_only()
                .map(|(c, _)| c.web.https())
                .unwrap_or(false);
            json(serde_json::json!({
                "user": user,
                "recovery_left": u.recovery.len(),
                "passkeys": passkeys,
                "https": https,
            }))
        }
        Op::AccountPassword { current, new, .. } => {
            let path = Path::new(paths::WEB_USERS_FILE);
            let _lock = Users::lock(path)?;
            let mut users = Users::load(path)?;
            let u = users.users.get_mut(user).context("account removed")?;
            if !webauth::verify_password(&current, &u.password) {
                bail!("the current password is wrong");
            }
            webauth::check_password_strength(&new)?;
            u.password = webauth::hash_password(&new)?;
            users.save(path)?;
            end_other_sessions(server, user, req.token.as_deref(), req.chat.as_deref());
            json("password changed; your other logins ended")
        }
        Op::AccountTotpBegin { .. } => {
            let secret = webauth::new_secret();
            let uri = webauth::otpauth_uri(user, &sys::hostname(), &secret);
            let qr = webauth::qr_svg(&uri)?;
            server
                .lock()
                .expect("lock")
                .pending_totp
                .insert(user.to_string(), (secret.clone(), now));
            json(serde_json::json!({ "secret": secret, "qr": qr }))
        }
        Op::AccountTotpFinish { code } => {
            let pending = server
                .lock()
                .expect("lock")
                .pending_totp
                .get(user)
                .filter(|(_, t)| now - t < PENDING_TOTP)
                .cloned();
            let Some((secret, _)) = pending else {
                bail!("start again: the new authenticator was not confirmed within 10 minutes");
            };
            let Some(step) = webauth::verify_totp(&secret, &code, now, 0) else {
                if let Some(secs) = webauth::totp_skew(&secret, &code, now) {
                    bail!(webauth::skew_message(secs));
                }
                bail!("that code does not match the new authenticator; check the phone's clock and try again");
            };
            let codes = webauth::new_recovery_codes();
            let path = Path::new(paths::WEB_USERS_FILE);
            let _lock = Users::lock(path)?;
            let mut users = Users::load(path)?;
            let u = users.users.get_mut(user).context("account removed")?;
            u.totp_secret = secret;
            u.last_step = step;
            u.recovery = codes
                .iter()
                .map(|c| webauth::hash_password(c))
                .collect::<Result<_>>()?;
            users.save(path)?;
            server.lock().expect("lock").pending_totp.remove(user);
            end_other_sessions(server, user, req.token.as_deref(), req.chat.as_deref());
            json(codes)
        }
        Op::ConfigSet { changes, .. } => {
            let r = ops::config_set(&changes, client, true)?;
            if r.web_moved.is_some() {
                // After this answer has gone back through the web process.
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(2));
                    let _ = sys::systemctl(&["try-restart", crate::units::WEB]);
                });
            }
            json(r)
        }
    }
}

/// What an account that is not a hub admin sees of the hub: the spaces
/// it may see (and how far), and their machines.
pub(super) fn see_only_yours(o: &mut ops::Overview, user: &str, admin: bool) -> Result<()> {
    let (_, state) = ctx::read_only()?;
    for s in &mut o.spaces {
        s.level = state.spaces.get(&s.name).and_then(|x| x.level(user, admin));
    }
    if admin {
        return Ok(());
    }
    o.spaces.retain(|s| s.level.is_some());
    for s in &mut o.spaces {
        // Who else it is shared with is for those who manage it.
        if s.level < Some(crate::state::Level::Manage) {
            s.shares.clear();
        }
    }
    let seen: std::collections::BTreeSet<String> =
        o.spaces.iter().map(|s| s.name.clone()).collect();
    let machines: std::collections::BTreeSet<String> = o
        .spaces
        .iter()
        .flat_map(|s| s.machines.iter().map(|m| m.host.clone()))
        .collect();
    o.hosts.retain(|h| machines.contains(&h.name));
    for h in &mut o.hosts {
        h.spaces.retain(|s| seen.contains(s));
    }
    o.hub.admin_from.clear();
    o.hub.denied_inbound.clear();
    Ok(())
}

/// After a password or authenticator change: every login of `user` but
/// this one ends.
pub(super) fn end_other_sessions(
    server: &Mutex<Server>,
    user: &str,
    keep: Option<&str>,
    keep_chat: Option<&str>,
) {
    let keep = keep.map(token_key);
    let keep_chat = keep_chat.map(token_key);
    let mut s = server.lock().expect("lock");
    s.sessions
        .retain(|t, x| x.user != user || Some(t) == keep.as_ref());
    s.unlocks
        .retain(|t, x| x.user != user || Some(t) == keep_chat.as_ref());
    s.save(crate::state::now(), true);
}
