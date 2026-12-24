//! What the hub asks of the bridge over its socket: chats, their turns, sending, stopping, answering.

use super::*;

/// One request from the hub.
pub(super) fn serve(b: &Arc<Bridge>, conn: UnixStream) -> Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut line = String::new();
    BufReader::new((&conn).take(MAX_REQUEST)).read_line(&mut line)?;
    let req: Value = serde_json::from_str(&line).context("not JSON")?;
    let reply = match handle(b, &req) {
        Ok(v) => json!({"ok": v}),
        Err(e) => json!({"error": format!("{e:#}")}),
    };
    let mut out = reply.to_string();
    out.push('\n');
    (&conn).write_all(out.as_bytes())?;
    Ok(())
}

pub(super) fn chat_id(req: &Value) -> Result<String> {
    let id = req["id"].as_str().unwrap_or("");
    if !bridge::id_ok(id) {
        bail!("no such chat: {id}");
    }
    Ok(id.to_string())
}

pub(super) fn known(b: &Bridge, id: &str) -> Result<()> {
    if !b.state.lock().expect("lock").sessions.contains_key(id) {
        bail!("no such chat: {id}");
    }
    Ok(())
}

pub(super) fn handle(b: &Arc<Bridge>, req: &Value) -> Result<Value> {
    let op = req["op"].as_str().unwrap_or("");
    match op {
        "list" => Ok(serde_json::to_value(list(
            b,
            req["archived"].as_bool().unwrap_or(false),
        ))?),
        "feed" => Ok(serde_json::to_value(feed(b, req)?)?),
        "models" => Ok(serde_json::to_value(models(b))?),
        "version" => Ok(json!({"version": env!("CARGO_PKG_VERSION")})),
        "remote" => bail!("Remote Control is Codex's; {} has none", b.who),
        "new" => {
            let msg = message_of(b, req)?;
            let id = new_session(b)?;
            {
                let mut st = b.state.lock().expect("lock");
                let t = now();
                let mut s = Session {
                    id: id.clone(),
                    title: one_line(&msg.text, 80),
                    created: t,
                    updated: t,
                    ..Default::default()
                };
                if let Some(c) = st.choices.get(&id) {
                    s.model = c.model.clone().unwrap_or_default().current;
                    s.effort = c.effort.clone().unwrap_or_default().current;
                }
                st.sessions.insert(id.clone(), s);
                claim(&mut st, &id);
                b.save(&st);
            }
            if let Err(e) = deliver(b, &id, &msg) {
                // Nothing was said in it: no chat to keep.
                let mut st = b.state.lock().expect("lock");
                st.sessions.remove(&id);
                st.live.remove(&id);
                st.version += 1;
                if st.spare.is_none() && st.open.contains(&id) {
                    st.spare = Some(id);
                }
                b.save(&st);
                return Err(e);
            }
            log(&format!("chat {}: started from the hub", short(&id)));
            Ok(json!({"id": id}))
        }
        "send" => {
            let id = chat_id(req)?;
            known(b, &id)?;
            let mut msg = message_of(b, req)?;
            {
                let mut st = b.state.lock().expect("lock");
                // Not past those about to go, between two turns.
                let others = |s: &Session| !s.held && !s.queue.is_empty();
                let wait = st.sessions.get(&id).is_some_and(others);
                // A chat from before the agent last started is loaded
                // first, which can take minutes: the message waits its
                // turn meanwhile, so that this answers at once. Kept
                // waiting for an answer, the hub gave up and said it had
                // failed; sent again, it went twice.
                let cold = !st.open.contains(&id);
                if wait || cold || !claim(&mut st, &id) {
                    msg.key = next_item(&mut st);
                    let s = st.sessions.get_mut(&id).context("no such chat")?;
                    if s.queue.len() >= MAX_QUEUE {
                        bail!("{MAX_QUEUE} messages wait in this chat already");
                    }
                    s.queue.push(msg);
                    s.updated = now();
                    st.live(&id);
                    b.save(&st);
                    drop(st);
                    let b = b.clone();
                    std::thread::spawn(move || go_on(&b, &id));
                    return Ok(json!({"queued": true}));
                }
            }
            if let Err(e) = deliver(b, &id, &msg) {
                release(b, &id, "");
                return Err(e);
            }
            Ok(json!({"queued": false}))
        }
        "unqueue" => {
            let id = chat_id(req)?;
            let key = req["key"].as_u64().unwrap_or(0);
            let mut st = b.state.lock().expect("lock");
            let s = st.sessions.get_mut(&id).context("no such chat")?;
            let Some(at) = s.queue.iter().position(|q| q.key == key) else {
                bail!("that message does not wait any more");
            };
            s.queue.remove(at);
            s.held &= !s.queue.is_empty();
            st.live(&id);
            b.save(&st);
            Ok(json!({}))
        }
        "resume" => {
            let id = chat_id(req)?;
            {
                let mut st = b.state.lock().expect("lock");
                let s = st.sessions.get_mut(&id).context("no such chat")?;
                if s.queue.is_empty() {
                    bail!("no message waits in this chat");
                }
                s.held = false;
                st.live(&id);
                b.save(&st);
            }
            let b = b.clone();
            std::thread::spawn(move || go_on(&b, &id));
            Ok(json!({}))
        }
        "stop" => {
            let id = chat_id(req)?;
            let working = b
                .state
                .lock()
                .expect("lock")
                .live
                .get(&id)
                .is_some_and(|l| l.working);
            if !working {
                bail!("{} is not working in this chat", b.who);
            }
            stop(b, &id)?;
            Ok(json!({}))
        }
        "answer" => {
            let id = chat_id(req)?;
            answer(b, &id, req)?;
            Ok(json!({}))
        }
        "name" => {
            let id = chat_id(req)?;
            let name = req["name"].as_str().unwrap_or("").trim().to_string();
            if name.is_empty() {
                bail!("no name");
            }
            let mut st = b.state.lock().expect("lock");
            let Some(s) = st.sessions.get_mut(&id) else {
                bail!("no such chat: {id}");
            };
            s.name = one_line(&name, 100);
            st.live(&id);
            b.save(&st);
            Ok(json!({}))
        }
        "archive" => {
            let id = chat_id(req)?;
            known(b, &id)?;
            if b.can("close") && b.state.lock().expect("lock").open.contains(&id) {
                if let Err(e) = b.call("session/close", json!({"sessionId": id}), QUICK) {
                    log(&format!("chat {}: closing: {e:#}", short(&id)));
                }
            }
            let mut st = b.state.lock().expect("lock");
            if let Some(s) = st.sessions.get_mut(&id) {
                s.archived = true;
                s.queue.clear();
                s.held = false;
            }
            st.open.remove(&id);
            st.choices.remove(&id);
            st.live.remove(&id);
            st.version += 1;
            b.save(&st);
            Ok(json!({}))
        }
        "unarchive" => {
            let id = chat_id(req)?;
            let mut st = b.state.lock().expect("lock");
            let Some(s) = st.sessions.get_mut(&id) else {
                bail!("no such chat: {id}");
            };
            s.archived = false;
            st.version += 1;
            b.save(&st);
            Ok(json!({}))
        }
        "delete" => {
            let id = chat_id(req)?;
            known(b, &id)?;
            if b.can("delete") {
                if let Err(e) = b.call("session/delete", json!({"sessionId": id}), QUICK) {
                    log(&format!(
                        "chat {}: deleting at {}: {e:#}",
                        short(&id),
                        b.who
                    ));
                }
            }
            let mut st = b.state.lock().expect("lock");
            st.sessions.remove(&id);
            st.open.remove(&id);
            st.choices.remove(&id);
            st.live.remove(&id);
            st.pending.retain(|p| p.session != id);
            st.version += 1;
            b.save(&st);
            drop(st);
            let _ = std::fs::remove_file(b.file(&id));
            Ok(json!({}))
        }
        _ => bail!("unknown request {op:?}"),
    }
}

/// A message from the hub, checked: something to send, its files there.
pub(super) fn message_of(b: &Bridge, req: &Value) -> Result<Queued> {
    let text = req["text"].as_str().unwrap_or("");
    let with: With = serde_json::from_value(req["with"].clone()).unwrap_or_default();
    if (text.trim().is_empty() && with.files.is_empty()) || text.len() > bridge::MAX_MESSAGE {
        bail!("nothing to send, or too much");
    }
    for f in &with.files {
        file_of(b, f)?;
    }
    Ok(Queued {
        key: 0,
        text: text.to_string(),
        with,
    })
}

/// A file added to a message, in the space: its path and size.
pub(super) fn file_of(b: &Bridge, f: &str) -> Result<(PathBuf, u64)> {
    if !bridge::upload_ok(f) {
        bail!("not a file added here: {f}");
    }
    let path = Path::new(&b.workdir).join(f);
    let meta = std::fs::symlink_metadata(&path)
        .ok()
        .filter(|m| m.is_file())
        .with_context(|| format!("{f} is not there any more"))?;
    Ok((path, meta.len()))
}

/// A message for the agent: its text, then each file (a picture shown to
/// the model where the agent takes pictures, else a link to it in the
/// space).
pub(super) fn prompt_of(b: &Bridge, msg: &Queued) -> Result<Value> {
    let mut prompt = Vec::new();
    if !msg.text.trim().is_empty() {
        prompt.push(json!({"type": "text", "text": msg.text}));
    }
    for f in &msg.with.files {
        let (path, size) = file_of(b, f)?;
        if bridge::is_picture(f) && b.can("image") && size <= MAX_PICTURE {
            use base64::Engine;
            let data = std::fs::read(&path)?;
            prompt.push(json!({"type": "image", "mimeType": bridge::picture_type(f),
                "data": base64::engine::general_purpose::STANDARD.encode(data)}));
        } else {
            prompt.push(json!({"type": "resource_link", "name": f,
                "uri": format!("file://{}", path.display())}));
        }
    }
    Ok(Value::Array(prompt))
}

/// A new chat at the agent: the spare one, if there is one.
pub(super) fn new_session(b: &Bridge) -> Result<String> {
    if let Some(id) = b.state.lock().expect("lock").spare.take() {
        return Ok(id);
    }
    open_new(b, SLOW)
}

/// Opens a new chat at the agent, signing in first if it asks and the hub
/// set a way up.
pub(super) fn open_new(b: &Bridge, wait: Duration) -> Result<String> {
    let params = json!({"cwd": b.workdir, "mcpServers": []});
    let r = match b.call_raw("session/new", params.clone(), wait) {
        Ok(r) => r,
        Err(e) if e.code == AUTH_REQUIRED => {
            let set =
                std::fs::read_to_string(b.dir.join(AUTH_FILE)).is_ok_and(|m| !m.trim().is_empty());
            if !set {
                bail!(
                    "{} needs signing in: sign the space in on the hub ({})",
                    b.who,
                    e.message
                );
            }
            authenticate(b, &methods_in(&b.dir));
            b.call("session/new", params, wait)?
        }
        Err(e) => bail!("{}: {}", b.who, e.message),
    };
    let id = r["sessionId"].as_str().unwrap_or("").to_string();
    if !bridge::id_ok(&id) {
        bail!("{} did not start a chat", b.who);
    }
    let mut st = b.state.lock().expect("lock");
    st.open.insert(id.clone());
    st.offered = true;
    if let Some(c) = choices_of(&r) {
        learn(b, &mut st, &id, c);
    }
    Ok(id)
}

/// Opens a chat made before the agent last started: resumed, or loaded
/// (the agent replays it, which the bridge has already).
pub(super) fn open_session(b: &Bridge, id: &str) -> Result<()> {
    if b.state.lock().expect("lock").open.contains(id) {
        return Ok(());
    }
    let params = json!({"sessionId": id, "cwd": b.workdir, "mcpServers": []});
    let r = if b.can("resume") {
        b.call("session/resume", params, SLOW)?
    } else if b.can("load") {
        b.state
            .lock()
            .expect("lock")
            .replaying
            .insert(id.to_string());
        let r = b.call("session/load", params, Duration::from_secs(300));
        b.state.lock().expect("lock").replaying.remove(id);
        r?
    } else {
        bail!(
            "{} cannot go on with a chat from before it last started: start a new chat",
            b.who
        );
    };
    let before = {
        let mut st = b.state.lock().expect("lock");
        st.open.insert(id.to_string());
        let s = st.sessions.get(id).cloned().unwrap_or_default();
        if let Some(c) = choices_of(&r) {
            learn(b, &mut st, id, c);
        }
        s
    };
    // The chat keeps the model it had, if the agent forgot and still has it.
    for (what, value) in [("model", &before.model), ("effort", &before.effort)] {
        if let Err(e) = set_choice(b, id, what, value) {
            log(&format!("chat {}: {what} as before: {e:#}", short(id)));
        }
    }
    Ok(())
}

/// Takes a chat for a turn, unless one is under way.
pub(super) fn claim(st: &mut State, id: &str) -> bool {
    let l = st.live(id);
    if l.working {
        return false;
    }
    l.working = true;
    l.stopped = false;
    l.turn += 1;
    l.items.clear();
    l.tools.clear();
    l.open = None;
    l.notice.clear();
    true
}

/// Gives a chat up whose message did not go; what waits behind it waits for
/// a person.
pub(super) fn release(b: &Bridge, id: &str, notice: &str) {
    let mut st = b.state.lock().expect("lock");
    if st.live.contains_key(id) {
        let l = st.live(id);
        l.working = false;
        l.notice = notice.to_string();
    }
    if let Some(s) = st.sessions.get_mut(id).filter(|s| !s.queue.is_empty()) {
        s.held = true;
        b.save(&st);
    }
}

/// Sends a message in a chat taken with `claim`: the agent works on it
/// until the prompt returns, in a thread of its own; the bridge keeps what
/// it says.
pub(super) fn deliver(b: &Arc<Bridge>, id: &str, msg: &Queued) -> Result<()> {
    let prompt = prompt_of(b, msg)?;
    open_session(b, id)?;
    // The model first: the efforts are those it takes.
    set_choice(b, id, "model", &msg.with.model)?;
    let offered = {
        let st = b.state.lock().expect("lock");
        let effort = st.choices.get(id).and_then(|c| c.effort.as_ref());
        effort.is_some_and(|e| e.has(&msg.with.effort))
    };
    if offered || msg.with.model.is_empty() {
        set_choice(b, id, "effort", &msg.with.effort)?;
    } else if !msg.with.effort.is_empty() {
        // Chosen together, from the efforts of another model.
        log(&format!(
            "chat {}: {} has no effort {}; it keeps its own",
            short(id),
            msg.with.model,
            msg.with.effort
        ));
    }
    let turn = {
        let mut st = b.state.lock().expect("lock");
        match st.live.get(id) {
            Some(l) if !l.stopped => {}
            _ => bail!("stopped before it was sent"),
        }
        // One that waited its turn (`go_on`) and was taken back meanwhile.
        let waited = msg.key != 0;
        let still = |s: &Session| s.queue.iter().any(|q| q.key == msg.key);
        if waited && !st.sessions.get(id).is_some_and(still) {
            bail!("taken back before it was sent");
        }
        let n = next_item(&mut st);
        if let Some(s) = st.sessions.get_mut(id) {
            s.updated = now();
            if s.title.is_empty() {
                s.title = one_line(&msg.text, 80);
            }
            // It leaves the saved queue only now, as it enters the chat's
            // file: a bridge that ends before this still has it waiting.
            s.queue.retain(|q| q.key != msg.key || !waited);
        }
        b.append(
            id,
            &[Line {
                t: now(),
                item: Item {
                    kind: "user".into(),
                    id: format!("m{n}"),
                    text: bridge::clip(&msg.text, MAX_TEXT),
                    files: msg.with.files.clone(),
                    ..Default::default()
                },
            }],
        );
        b.save(&st);
        st.live(id).turn
    };
    let b2 = b.clone();
    let id2 = id.to_string();
    std::thread::spawn(move || {
        let r = b2.call_raw(
            "session/prompt",
            json!({"sessionId": id2, "prompt": prompt}),
            TURN,
        );
        finish(&b2, &id2, turn, r);
        go_on(&b2, &id2);
    });
    Ok(())
}

/// Sends the next message waiting in a chat, if it is free and they may go.
pub(super) fn go_on(b: &Arc<Bridge>, id: &str) {
    let msg = {
        let mut st = b.state.lock().expect("lock");
        let ready = |s: &Session| !s.held && !s.queue.is_empty();
        if !st.sessions.get(id).is_some_and(ready) || !claim(&mut st, id) {
            return;
        }
        // It stays in the queue until `deliver` has put it in the chat.
        let Some(msg) = st.sessions.get(id).and_then(|s| s.queue.first().cloned()) else {
            return;
        };
        msg
    };
    if let Err(e) = deliver(b, id, &msg) {
        log(&format!("chat {}: a queued message: {e:#}", short(id)));
        // Still waiting: held, with why. Taken back meanwhile: nothing
        // to say.
        let waits = {
            let mut st = b.state.lock().expect("lock");
            let waits = st
                .sessions
                .get_mut(id)
                .filter(|s| s.queue.iter().any(|q| q.key == msg.key))
                .map(|s| s.held = true)
                .is_some();
            b.save(&st);
            waits
        };
        release(
            b,
            id,
            &if waits {
                format!("{e:#}")
            } else {
                String::new()
            },
        );
    }
}

/// A turn ended: what it said goes to the chat's file, with how it ended
/// if not well. `turn`: which one; one given up already (`stop`) ends
/// once only, whatever the agent answers later.
pub(super) fn finish(b: &Bridge, id: &str, turn: u64, r: std::result::Result<Value, RpcError>) {
    let mut st = b.state.lock().expect("lock");
    if !st.live.get(id).is_some_and(|l| l.working && l.turn == turn) {
        return;
    }
    let n = next_item(&mut st);
    let Some(l) = st.live.get_mut(id) else {
        return;
    };
    let mut items = std::mem::take(&mut l.items);
    l.working = false;
    l.stopped = false;
    l.open = None;
    l.tools.clear();
    let end = |kind: &str, text: String| Item {
        kind: kind.into(),
        id: format!("m{n}-end"),
        text,
        ..Default::default()
    };
    let how = match &r {
        Ok(v) => v["stopReason"].as_str().unwrap_or("end_turn").to_string(),
        Err(e) => {
            items.push(end("error", bridge::clip(&e.message, MAX_OUTPUT)));
            l.notice = e.message.clone();
            "error".into()
        }
    };
    match how.as_str() {
        "cancelled" => items.push(end("note", "stopped".into())),
        "refusal" => items.push(end("note", format!("{} declined to go on", b.who))),
        "max_tokens" | "max_turn_requests" => items.push(end(
            "note",
            format!("{} stopped: it reached its limit ({how})", b.who),
        )),
        _ => {}
    }
    // A tool call left running when the turn ended did not finish.
    for it in &mut items {
        if it.status == "inProgress" {
            it.status = if how == "cancelled" {
                "declined"
            } else {
                "failed"
            }
            .into();
        }
        it.text = bridge::clip(&it.text, MAX_TEXT);
    }
    st.pending.retain(|p| p.session != id);
    if let Some(s) = st.sessions.get_mut(id) {
        s.updated = now();
        // What waits goes on by itself only after a turn that ended well.
        s.held = how != "end_turn" && !s.queue.is_empty();
    }
    let t = now();
    let lines: Vec<Line> = items.into_iter().map(|item| Line { t, item }).collect();
    b.append(id, &lines);
    // In the chat's file now: what `keep_turns` kept of it is done with
    // (under the lock, so that it does not keep it once more).
    let _ = std::fs::remove_file(b.turn_file(id));
    st.live(id);
    b.save(&st);
    drop(st);
    log(&format!("chat {}: turn ended ({how})", short(id)));
}

/// Stops a turn: the agent is told, and what it waits on is cancelled.
pub(super) fn stop(b: &Arc<Bridge>, id: &str) -> Result<()> {
    let (waiting, turn): (Vec<Pending>, u64) = {
        let mut st = b.state.lock().expect("lock");
        let (mine, rest): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut st.pending)
            .into_iter()
            .partition(|p| p.session == id);
        st.pending = rest;
        let l = st.live(id);
        l.stopped = true;
        (mine, l.turn)
    };
    for p in waiting {
        let _ = b.write(&json!({"jsonrpc": "2.0", "id": p.rpc,
            "result": {"outcome": {"outcome": "cancelled"}}}));
    }
    b.notify("session/cancel", json!({"sessionId": id}))?;
    // An agent that does not answer the stop is not waited on for ever.
    let (b, id) = (b.clone(), id.to_string());
    std::thread::spawn(move || {
        std::thread::sleep(STOP_WAIT);
        let (stuck, others) = {
            let st = b.state.lock().expect("lock");
            let at_work = |l: &Live| l.working;
            (
                st.live
                    .get(&id)
                    .is_some_and(|l| l.working && l.turn == turn),
                st.live.iter().any(|(k, l)| *k != id && at_work(l)),
            )
        };
        if !stuck {
            return;
        }
        log(&format!(
            "chat {}: {} did not stop when told",
            short(&id),
            b.who
        ));
        if others {
            // It is at work in other chats: this one is given up, for a
            // person to go on in.
            let message = format!(
                "{} did not stop when told. It may still be at this: restart the space to end it for sure.",
                b.who
            );
            finish(&b, &id, turn, Err(RpcError { code: 0, message }));
        } else {
            // Nothing else to lose: it is ended, and started anew. The
            // turn is kept, marked as cut short (`recover_turns`).
            log(&format!("ending {}, to start it anew", b.who));
            keep_turns(&b);
            std::process::exit(1);
        }
    });
    Ok(())
}

/// The option of the first kind the agent offers.
pub(super) fn option_of(params: &Value, kinds: &[&str]) -> Option<String> {
    let opts = params["options"].as_array()?;
    kinds.iter().find_map(|k| {
        opts.iter()
            .find(|o| o["kind"] == *k)
            .and_then(|o| o["optionId"].as_str().map(str::to_string))
    })
}

/// Answers a permission request: accept (once), session (always, in this
/// chat as the agent sees it), decline, or cancel (and stop the turn).
pub(super) fn answer(b: &Arc<Bridge>, id: &str, req: &Value) -> Result<()> {
    let key = req["ask"].as_u64().unwrap_or(0);
    let decision = req["decision"].as_str().unwrap_or("");
    let p = {
        let mut st = b.state.lock().expect("lock");
        let Some(at) = st
            .pending
            .iter()
            .position(|p| p.key == key && p.session == id)
        else {
            bail!("{} is not waiting on that any more", b.who);
        };
        let p = st.pending.remove(at);
        st.live(id);
        p
    };
    let chosen = match decision {
        "accept" => option_of(&p.params, &["allow_once", "allow_always"]),
        "session" => option_of(&p.params, &["allow_always", "allow_once"]),
        "decline" => option_of(&p.params, &["reject_once", "reject_always"]),
        _ => None,
    };
    let outcome = match chosen {
        Some(o) => json!({"outcome": "selected", "optionId": o}),
        None => json!({"outcome": "cancelled"}),
    };
    b.write(&json!({"jsonrpc": "2.0", "id": p.rpc, "result": {"outcome": outcome}}))?;
    if decision == "cancel" {
        stop(b, id)?;
    }
    log(&format!("chat {}: answered ({decision})", short(id)));
    Ok(())
}

pub(super) fn ask_of(p: &Pending, workdir: &str) -> Ask {
    let call = &p.params["toolCall"];
    let title = call["title"].as_str().unwrap_or("").to_string();
    let mut a = Ask {
        key: p.key,
        ..Default::default()
    };
    let it = tool_item(call);
    match call["kind"].as_str().unwrap_or("") {
        "execute" => {
            a.kind = "command".into();
            a.text = command_of(&call["rawInput"]).unwrap_or(title);
            a.detail = format!("in {workdir}");
        }
        "edit" | "delete" | "move" => {
            a.kind = "files".into();
            a.text = title;
            a.detail = if it.detail.is_empty() {
                it.text
            } else {
                format!("{}\n\n{}", it.text, it.detail)
            };
        }
        _ => {
            a.kind = "permissions".into();
            a.text = title;
            a.detail = if call["rawInput"].is_null() {
                String::new()
            } else {
                serde_json::to_string_pretty(&call["rawInput"]).unwrap_or_default()
            };
        }
    }
    a.text = bridge::clip(&a.text, MAX_OUTPUT);
    a.detail = bridge::clip(&a.detail, MAX_DIFF);
    a
}

/// What a chat is doing, for the list.
pub(super) fn state_of(st: &State, id: &str) -> String {
    if st.pending.iter().any(|p| p.session == id) {
        return "waiting".into();
    }
    match st.live.get(id) {
        Some(l) if l.working => "working".into(),
        Some(l) if !l.notice.is_empty() => "error".into(),
        _ => String::new(),
    }
}

pub(super) fn title_of(s: &Session) -> String {
    if !s.name.is_empty() {
        s.name.clone()
    } else {
        s.title.clone()
    }
}

pub(super) fn list(b: &Bridge, archived: bool) -> Vec<Chat> {
    let st = b.state.lock().expect("lock");
    let mut out: Vec<Chat> = st
        .sessions
        .values()
        .filter(|s| s.archived == archived)
        .map(|s| Chat {
            id: s.id.clone(),
            title: title_of(s),
            created: s.created,
            updated: s.updated,
            state: state_of(&st, &s.id),
        })
        .collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.updated));
    out
}

/// A chat's items in its file, a turn starting at each message sent.
/// A chat's file as last read: its size and time then, how many turns
/// came before the ones kept, and those (the latest `KEPT_TURNS`).
pub(super) type ChatRead = (
    (u64, Option<std::time::SystemTime>),
    usize,
    Arc<Vec<Vec<Item>>>,
);

/// The most turns a page asks for (`feed`).
pub(super) const KEPT_TURNS: usize = 500;

/// A chat's latest turns, and how many there are before them. The file
/// changes only as a turn starts or ends, while a page asks every second
/// as the agent works: read again each time, a chat of 10 MB cost a third
/// of a second under the bridge's one lock.
pub(super) fn turns_of(b: &Bridge, id: &str) -> (usize, Arc<Vec<Vec<Item>>>) {
    let file = b.file(id);
    let stamp = std::fs::metadata(&file)
        .map(|m| (m.len(), m.modified().ok()))
        .unwrap_or_default();
    let mut read = b.read.lock().expect("lock");
    if let Some((was, before, turns)) = read.get(id) {
        if *was == stamp {
            return (*before, turns.clone());
        }
    }
    let mut turns = read_turns(&file);
    let before = turns.len().saturating_sub(KEPT_TURNS);
    turns.drain(..before);
    let turns = Arc::new(turns);
    // The few chats being looked at.
    if read.len() >= 4 {
        read.clear();
    }
    read.insert(id.to_string(), (stamp, before, turns.clone()));
    (before, turns)
}

pub(super) fn read_turns(path: &Path) -> Vec<Vec<Item>> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut turns: Vec<Vec<Item>> = Vec::new();
    for line in text.lines() {
        let Ok(l) = serde_json::from_str::<Line>(line) else {
            continue;
        };
        if l.item.kind == "user" || turns.is_empty() {
            turns.push(Vec::new());
        }
        if let Some(t) = turns.last_mut() {
            t.push(l.item);
        }
    }
    turns
}

pub(super) fn feed(b: &Bridge, req: &Value) -> Result<Feed> {
    let id = chat_id(req)?;
    let since = req["since"].as_u64().unwrap_or(0);
    let turns = usize::try_from(req["turns"].as_u64().unwrap_or(30).clamp(1, 500)).unwrap_or(30);
    // Held while the file is read: a turn that ends meanwhile would be in
    // neither.
    let st = b.state.lock().expect("lock");
    if !st.sessions.contains_key(&id) {
        bail!("no such chat: {id}");
    }
    let v = st.live.get(&id).map_or(0, |l| l.version);
    if v > 0 && v == since {
        return Ok(Feed {
            version: v,
            same: true,
            ..Default::default()
        });
    }
    let (before, all) = turns_of(b, &id);
    let skip = all.len().saturating_sub(turns);
    let mut items: Vec<Item> = all[skip..].iter().flatten().cloned().collect();
    let skip = skip + before;
    let live = st.live.get(&id);
    if let Some(l) = live.filter(|l| l.working) {
        items.extend(l.items.iter().cloned());
    }
    let session = st.sessions.get(&id).cloned().unwrap_or_default();
    Ok(Feed {
        version: live.map_or(0, |l| l.version),
        same: false,
        title: title_of(&session),
        state: state_of(&st, &id),
        items,
        more: skip > 0,
        asks: st
            .pending
            .iter()
            .filter(|p| p.session == id)
            .map(|p| ask_of(p, &b.workdir))
            .collect(),
        notice: live.map(|l| l.notice.clone()).unwrap_or_default(),
        model: session.model,
        effort: session.effort,
        queued: session.queue,
        held: session.held,
        ..Default::default()
    })
}
