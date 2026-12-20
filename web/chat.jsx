// The new view of a Codex or Antigravity chat, on assistant-ui: it draws the
// messages, keeps the scroll, and has the message box and its files. What
// the agent asks, its state and the queue stay the hub's own HTML
// (#chat-state, as in the classic view): what may be allowed, and by whom,
// is decided and drawn in one place. t() and btLogin() are app.js's.
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import {
  AssistantRuntimeProvider, AttachmentPrimitive, ComposerPrimitive, MessagePrimitive,
  ThreadPrimitive, useAuiState, useExternalStoreRuntime,
} from "@assistant-ui/react";
import { MarkdownTextPrimitive } from "@assistant-ui/react-markdown";
import remarkGfm from "remark-gfm";

const t = window.t;
const page = document.querySelector(".aui-page");
const stateEl = document.getElementById("chat-state");
const titleEl = document.getElementById("chat-title");
const picker = window.btModelPicker(document.getElementById("chat-foot"));
const here = page.dataset.here;
const MAX_FILE = 10 * 1024 * 1024;
// Read once: a new array each time would be a new message box each time.
const PLUGINS = [remarkGfm];

const json = (r) => {
  if (r.redirected && new URL(r.url).pathname === "/login") {
    window.location.assign(window.btLogin());
    throw new Error(t("logged out"));
  }
  return r.json();
};
const post = (action, fields) => {
  const body = new URLSearchParams(fields);
  body.set("csrf", page.dataset.csrf);
  body.set("js", "1");
  return fetch(`${here}/${action}`, { method: "POST", body, credentials: "same-origin" })
    .then(json)
    .then((j) => {
      if (j.error) throw new Error(j.error);
      return j;
    });
};

// What the agent did between two things said (commands, tools, thinking,
// notes), as one part that opens and closes as a whole; one alone stays as
// it is.
function fold(steps) {
  if (steps.length === 1) {
    const [{ it, id }] = steps;
    return it.kind === "reasoning"
      ? { type: "reasoning", text: it.text }
      : { type: "tool-call", toolCallId: id, toolName: it.kind, args: {}, artifact: it, result: "" };
  }
  return {
    type: "tool-call",
    toolCallId: `steps-${steps[0].id}`,
    toolName: "steps",
    args: {},
    artifact: { kind: "steps", steps },
    result: "",
  };
}

// The hub's list of things said and done, as messages: all the agent does
// between two messages of a person's is one message of several parts.
function toMessages(feed) {
  const out = [];
  const seen = new Set();
  // Each id once: assistant-ui finds messages and parts by theirs.
  const once = (id) => {
    let x = id;
    for (let n = 2; seen.has(x); n++) x = `${id}~${n}`;
    seen.add(x);
    return x;
  };
  let cur = null;
  let steps = [];
  const close = () => {
    if (steps.length) cur.content.push(fold(steps));
    steps = [];
  };
  feed.items.forEach((it, i) => {
    const id = once(it.id || `${it.kind}-${i}`);
    if (it.kind === "user") {
      close();
      cur = null;
      out.push({
        role: "user",
        id,
        content: [{ type: "text", text: it.text || "" }],
        metadata: { custom: { by: it.by, files: it.files || [] } },
      });
      return;
    }
    if (!cur) out.push((cur = { role: "assistant", id: `a-${id}`, content: [] }));
    // What is said stays in sight, and so does an error.
    if (it.kind === "agent" || it.kind === "plan" || it.kind === "error") {
      close();
      if (it.kind === "agent") cur.content.push({ type: "text", text: it.text });
      else if (it.kind === "plan") cur.content.push({ type: "text", text: `*${t("Plan")}*\n\n${it.text}` });
      else cur.content.push(fold([{ it, id }]));
    } else steps.push({ it, id });
  });
  close();
  if (cur) {
    const busy = feed.state === "working" || feed.state === "waiting";
    cur.status = busy ? { type: "running" } : { type: "complete", reason: "stop" };
  }
  return out;
}

const Link = ({ node, ...p }) => <a {...p} target="_blank" rel="noopener noreferrer" />;
// A picture an answer points to is a link: the page loads none.
const Picture = ({ src, alt }) => <Link href={src}>{alt || src}</Link>;
const Table = ({ node, ...p }) => <div className="table"><table {...p} /></div>;
const Pre = ({ node, ...p }) => <pre className="code" {...p} />;
const MD = { a: Link, img: Picture, table: Table, pre: Pre };
const Markdown = () => <MarkdownTextPrimitive remarkPlugins={PLUGINS} components={MD} />;

const Thinking = ({ text }) => (
  <details className="tool thinking">
    <summary>{t("Thinking")}</summary>
    <div className="msg assistant aui-plain">{text}</div>
  </details>
);

function badge({ kind, status, exit }) {
  if (status === "inProgress") return ["ok", kind === "files" ? t("changing") : t("running")];
  if (status === "declined") return ["", t("declined")];
  if (kind === "command" && exit) return ["bad", t("exit {code}", { code: exit })];
  if (status === "failed") return ["bad", t("failed")];
  return null;
}
const diffClass = (l) =>
  l.startsWith("+++") || l.startsWith("---") ? "head" : l[0] === "+" ? "add" : l[0] === "-" ? "del" : "";

const stepNames = () => ({ command: "$", files: t("Edit"), tool: t("Tool"), search: t("Search") });
const firstLine = (text) => (text || "").split("\n")[0];

// Several steps under one line, closed until asked for: how many, the
// latest of them, and whether one runs or failed.
const Steps = ({ steps }) => {
  const { it: latest } = steps[steps.length - 1];
  const name = latest.kind === "reasoning" ? t("Thinking") : stepNames()[latest.kind];
  const said = steps.some(({ it }) => it.status === "inProgress")
    ? ["ok", t("running")]
    : steps.some(({ it }) => it.status === "failed" || (it.kind === "command" && it.exit))
      ? ["bad", t("failed")]
      : null;
  return (
    <details className="tool steps">
      <summary>
        <span className="tool-name">{t("{n} steps", { n: steps.length })}</span>
        {" "}{name && `${name} `}{latest.kind !== "reasoning" && <code>{firstLine(latest.text)}</code>}
        {said && <> <span className={`badge ${said[0]}`}>{said[1]}</span></>}
      </summary>
      <div className="steps-list">
        {steps.map(({ it, id }) => (it.kind === "reasoning" ? <Thinking key={id} text={it.text} /> : <Done key={id} artifact={it} />))}
      </div>
    </details>
  );
};

// A command, changed files, a tool; or a note, an error.
const Done = ({ artifact: it }) => {
  if (it.kind === "steps") return <Steps steps={it.steps} />;
  const names = stepNames();
  const name = names[it.kind];
  if (!name) return <div className={it.kind === "error" ? "msg note t-bad" : "msg note"}>{it.text}</div>;
  const lines = it.text.split("\n");
  const rest = lines.length > 1;
  const said = badge(it);
  const detail = it.detail || "";
  return (
    <details className="tool">
      <summary>
        <span className="tool-name">{name}</span> <code>{lines[0]}{rest ? " …" : ""}</code>
        {said && <> <span className={`badge ${said[0]}`}>{said[1]}</span></>}
      </summary>
      <pre className="code">
        {rest && `${it.text}\n\n`}
        {it.kind === "files"
          ? detail.split("\n").map((l, i) => <span key={i} className={diffClass(l)}>{`${l}\n`}</span>)
          : detail || (it.kind === "command" ? t("(no output)") : "")}
      </pre>
    </details>
  );
};

// Its name, and the address of a picture saved on the hub.
const SentFile = ({ file: { name, picture } }) => picture
  ? <a className="sent-pic" href={picture} target="_blank" rel="noopener" title={name}><img src={picture} alt={name} /></a>
  : <span className="sent-file">{`📎 ${name}`}</span>;
const UserMessage = () => {
  const { by, files = [] } = useAuiState((s) => s.message.metadata.custom) || {};
  const text = useAuiState((s) => s.message.content.some((p) => p.type === "text" && p.text));
  return (
    <MessagePrimitive.Root className="msg user">
      {by && <span className="by">{by}</span>}
      {text && <div className="bubble"><MessagePrimitive.Parts /></div>}
      {files.length > 0 && <div className="sent-files">{files.map((f, i) => <SentFile key={i} file={f} />)}</div>}
    </MessagePrimitive.Root>
  );
};
const AgentMessage = () => (
  <MessagePrimitive.Root className="msg assistant">
    <MessagePrimitive.Parts components={{ Text: Markdown, Reasoning: Thinking, tools: { Override: Done } }} />
  </MessagePrimitive.Root>
);
const MESSAGES = { UserMessage, AssistantMessage: AgentMessage };

const AttachedFile = ({ attachment: a }) => {
  const s = a.status;
  const error = s.type === "incomplete" ? s.message : "";
  return (
    <AttachmentPrimitive.Root className={`att${error ? " bad" : ""}`}>
      <span className="att-name">{error ? `${a.name}: ${error}` : s.type === "running" ? `${a.name} …` : a.name}</span>
      <AttachmentPrimitive.Remove className="att-x" aria-label={t("Remove {name}", { name: a.name })}>×</AttachmentPrimitive.Remove>
    </AttachmentPrimitive.Root>
  );
};

// A part of the page the hub drew, taken in here as it is.
const Hub = ({ id }) => {
  const el = useRef(null);
  useLayoutEffect(() => {
    const part = document.getElementById(id);
    if (part) el.current.append(part);
  }, [id]);
  return <div ref={el} className="aui-hub" />;
};

const readFile = (file) => new Promise((done, fail) => {
  const r = new FileReader();
  r.onload = () => done(String(r.result).replace(/^data:[^,]*,/, ""));
  r.onerror = () => fail(new Error(t("could not be read")));
  r.readAsDataURL(file);
});

function Chat() {
  const [feed, setFeed] = useState({ items: [], state: "", more: false });
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [uploading, setUploading] = useState(0);
  const now = useRef({ version: 0, turns: 30, lively: false, reading: null, again: false, timer: 0 }).current;
  // Files saved in the space, by attachment id.
  const saved = useRef(new Map()).current;
  const runtime = useRef(null);

  // One read at a time; one asked for meanwhile runs right after.
  const read = useCallback(() => {
    if (now.reading) {
      now.again = true;
      return now.reading;
    }
    clearTimeout(now.timer);
    const go = async () => {
      do {
        now.again = false;
        try {
          const j = await fetch(`${here}/feed?view=new&turns=${now.turns}&since=${now.version}`, { credentials: "same-origin" }).then(json);
          if (j.error) setError(j.error);
          else if (!j.same) {
            now.version = j.version;
            now.lively = j.state === "working" || j.state === "waiting";
            setFeed(j);
            setLoading(false);
            if (j.title) titleEl.textContent = j.title;
            if (stateEl.innerHTML !== j.state_html) stateEl.innerHTML = j.state_html;
            picker.uses(j);
          }
        } catch (e) { /* try again later */ }
      } while (now.again);
      now.reading = null;
      if (!document.hidden) now.timer = setTimeout(read, now.lively ? 1000 : 4000);
    };
    now.reading = go();
    return now.reading;
  }, []);

  useEffect(() => {
    read();
    const seen = () => { if (!document.hidden) read(); };
    // The hub's own forms: answers, Stop, the queue; without leaving the page.
    const act = (e) => {
      e.preventDefault();
      const form = e.target;
      const fields = new FormData(form);
      if (e.submitter && e.submitter.name) fields.set(e.submitter.name, e.submitter.value);
      const buttons = form.querySelectorAll("button");
      buttons.forEach((b) => { b.disabled = true; });
      post(form.getAttribute("action").split("/").pop(), fields)
        .then(() => { setError(""); return read(); })
        .catch((x) => setError(x.message))
        .then(() => buttons.forEach((b) => { b.disabled = false; }));
    };
    stateEl.addEventListener("submit", act);
    document.addEventListener("visibilitychange", seen);
    return () => {
      stateEl.removeEventListener("submit", act);
      document.removeEventListener("visibilitychange", seen);
    };
  }, [read]);

  const send = useCallback(async (m) => {
    const text = m.content.filter((p) => p.type === "text").map((p) => p.text).join("\n");
    const files = (m.attachments || []).filter((a) => saved.has(a.id));
    if (!text.trim() && !files.length) return;
    try {
      await post("send", { text, files: files.map((a) => saved.get(a.id)).join("\n"), ...picker.chosen() });
      picker.sent();
      setError("");
      now.lively = true;
      await read();
    } catch (e) {
      // Nothing typed is lost: back into the box, unless more was typed.
      setError(e.message);
      const box = runtime.current.thread.composer;
      if (!box.getState().text) box.setText(text);
      for (const a of files) await box.addAttachment({ id: a.id, type: a.type, name: a.name, content: [] });
    }
  }, [read]);

  const attachments = useMemo(() => ({
    accept: "*",
    async *add({ file }) {
      const a = { id: crypto.getRandomValues(new Uint32Array(4)).join("-"), type: "file", name: file.name || "pasted.png", contentType: file.type, file };
      if (file.size > MAX_FILE) {
        yield { ...a, status: { type: "incomplete", reason: "error", message: t("over 10 MB") } };
        return;
      }
      setUploading((n) => n + 1);
      try {
        yield { ...a, status: { type: "running", reason: "uploading", progress: 0 } };
        const j = await post("upload", { filename: a.name, data: await readFile(file) });
        saved.set(a.id, j.data);
        yield { ...a, status: { type: "requires-action", reason: "composer-send" } };
      } catch (e) {
        yield { ...a, status: { type: "incomplete", reason: "error", message: e.message } };
      } finally {
        setUploading((n) => n - 1);
      }
    },
    async remove(a) { saved.delete(a.id); },
    async send(a) { return { ...a, status: { type: "complete" }, content: [] }; },
  }), []);

  const messages = useMemo(() => toMessages(feed), [feed]);
  const working = feed.state === "working" || feed.state === "waiting";
  runtime.current = useExternalStoreRuntime({
    messages,
    convertMessage: (m) => m,
    isLoading: loading,
    isRunning: working,
    isSendDisabled: uploading > 0,
    hasEarlier: !!feed.more,
    onLoadEarlier: async () => {
      now.turns = Math.min(now.turns * 3, 500);
      now.version = 0;
      await read();
    },
    onNew: send,
    // While the agent works the bridge takes the message or queues it: the
    // queue itself is the hub's, drawn in #chat-state.
    queue: { items: [], steerItems: [], enqueue: send, steer: send, move() {}, edit() {}, remove() {} },
    adapters: { attachments },
  });

  const keys = (e) => {
    // Safari tells the Enter that ends a composed word by this code alone.
    if (e.key === "Enter" && e.keyCode === 229) e.preventDefault();
  };
  return (
    <AssistantRuntimeProvider runtime={runtime.current}>
      <ThreadPrimitive.Root className="aui-thread">
        <ThreadPrimitive.Viewport className="aui-viewport chat-log" aria-live="polite" translate="no">
          {feed.more && feed.items.length > 0 && (
            <p className="older"><ThreadPrimitive.LoadEarlier className="link">{t("Load earlier messages")}</ThreadPrimitive.LoadEarlier></p>
          )}
          <ThreadPrimitive.Messages components={MESSAGES} />
        </ThreadPrimitive.Viewport>
        <div className="aui-foot">
          <ThreadPrimitive.ScrollToBottom className="aui-down" aria-label={t("To the newest message")}>↓</ThreadPrimitive.ScrollToBottom>
          {error && <pre className="flash err">{error}</pre>}
          <Hub id="chat-state" />
          {page.dataset.may && (
            <ComposerPrimitive.AttachmentDropzone asChild>
              <ComposerPrimitive.Root className="composer">
                <div className="attached"><ComposerPrimitive.Attachments>{({ attachment }) => <AttachedFile attachment={attachment} />}</ComposerPrimitive.Attachments></div>
                <div className="composer-row">
                  <ComposerPrimitive.AddAttachment className="plus" multiple aria-label={t("Add files or pictures")} title={t("Add files or pictures")}>+</ComposerPrimitive.AddAttachment>
                  <ComposerPrimitive.Input id="chat-text" rows={1} maxRows={12} placeholder={page.dataset.placeholder} cancelOnEscape={false}
                    unstable_insertNewlineOnTouchEnter onKeyDown={keys} />
                  <ComposerPrimitive.Send className="primary send">{t("Send")}</ComposerPrimitive.Send>
                </div>
              </ComposerPrimitive.Root>
            </ComposerPrimitive.AttachmentDropzone>
          )}
          <Hub id="chat-foot" />
        </div>
      </ThreadPrimitive.Root>
    </AssistantRuntimeProvider>
  );
}

createRoot(document.getElementById("aui")).render(<Chat />);
