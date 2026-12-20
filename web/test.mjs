// The new chat view in real browsers, under the hub's own page policy, with
// the hub's script and styles and a stand-in for its chat pages (src/web.rs:
// codex_page, codex_feed, codex_post). `npm test -- webkit` for another one.
import http from "node:http";
import fs from "node:fs";
import * as playwright from "playwright";

const rust = fs.readFileSync("../src/web.rs", "utf8");
const CSP = rust.match(/"Content-Security-Policy", "([^"]+)"/)[1];
const asset = (f) => fs.readFileSync(`../src/assets/${f}`);
const HERE = "/space/s/antigravity/c1";
const PIXEL = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");

const s = { version: 1, state: "", items: [], queued: [], asks: [], posts: [], refuse: "", turn: null };
let n = 0;
const bump = () => { s.version++; };
for (let i = 0; i < 30; i++) {
  s.items.push({ kind: "user", id: `u${i}`, text: `question ${i}`, by: "alex" });
  s.items.push({ kind: "reasoning", id: `r${i}`, text: "let me see" });
  s.items.push({ kind: "command", id: `c${i}`, text: "ls -la\nid", detail: `out ${i}`, status: "completed", exit: i % 2 });
  s.items.push({ kind: "files", id: `f${i}`, text: "update a.txt", detail: "--- a\n+++ b\n-old\n+new", status: "completed" });
  s.items.push({ kind: "agent", id: `t${i}`, text: `**answer** ${i} [link](https://example.com/) ![pic](https://example.com/x.png) <b onclick="x()">raw</b>\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n\`\`\`sh\nls\n\`\`\`` });
}
// The agent's ids are not always its own for each thing.
s.items.push({ kind: "note", id: "same", text: "note one" }, { kind: "error", id: "same", text: "error two" });
const said = (text, files) => {
  s.items.push({ kind: "user", id: `u-${n++}`, text, files });
  s.turn = { kind: "agent", id: `t-${n++}`, text: "working" };
  s.items.push(s.turn);
  s.state = "working";
  if (text.includes("ask")) { s.state = "waiting"; s.asks = [1]; }
  bump();
};
const word = () => { s.turn.text += ` word${n++}`; bump(); };
const done = () => {
  s.state = "";
  bump();
  const q = s.queued.shift();
  if (q) said(q.text, q.files);
};
const button = (action, label, more = "") =>
  `<form method="post" action="${HERE}/${action}" class="inline codex-stop"><input type="hidden" name="csrf" value="tok">${more}<button>${label}</button></form>`;
const stateHtml = () =>
  s.asks.map((k) => `<div class="chat-state asking"><b>asks to run</b>${button("answer", "Allow once", `<input type="hidden" name="ask" value="${k}"><input type="hidden" name="decision" value="accept">`)}</div>`).join("") +
  (s.state === "working" ? `<div class="chat-state busy">working${button("stop", "Stop")}</div>` : "") +
  s.queued.map((q) => `<div class="queued"><div class="bubble">${q.text}</div>${button("unqueue", "Remove", `<input type="hidden" name="key" value="${q.key}">`)}</div>`).join("");
const pageHtml = () => `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<link rel="stylesheet" href="/static/app.css"><script src="/static/app.js" defer></script></head><body><header class="top"><div class="bar">blackthorn</div></header><main>
<div class="aui-page" data-here="${HERE}" data-csrf="tok" data-may="1" data-placeholder="Message Antigravity"><div class="page-head"><h1 class="chat-h" id="chat-title">t</h1></div>
<div id="aui"></div><div id="chat-state"></div><div id="chat-foot"><div class="composer-foot"><div class="codex-model"><label>Model <select name="model" class="model-pick"><option value="pro" data-efforts="low|high">Pro</option><option value="flash" data-efforts="low">Flash</option></select></label>
<label>Effort <select name="effort" class="effort-pick"><option>low</option><option selected>high</option></select></label><span class="model-note" hidden>next</span></div></div></div></div>
<script src="/static/chat.js" defer></script></main></body></html>`;

const server = http.createServer((req, res) => {
  const u = new URL(req.url, "http://hub");
  let body = "";
  req.on("data", (d) => { body += d; }).on("end", () => {
    res.setHeader("Content-Security-Policy", CSP);
    res.setHeader("X-Content-Type-Options", "nosniff");
    const send = (type, data, code = 200) => { res.writeHead(code, { "Content-Type": type }); res.end(data); };
    const json = (o, code) => send("application/json", JSON.stringify(o), code);
    if (u.pathname.startsWith("/static/")) return send(u.pathname.endsWith(".css") ? "text/css" : "text/javascript", asset(u.pathname.slice(8)));
    if (u.pathname.startsWith("/space/s/picture/")) return send("image/png", PIXEL);
    if (u.pathname === HERE) return send("text/html", pageHtml());
    if (u.pathname === `${HERE}/feed`) {
      if (Number(u.searchParams.get("since")) === s.version) return json({ same: true, version: s.version });
      const all = Number(u.searchParams.get("turns")) > 30;
      const older = all ? [{ kind: "user", id: "first", text: "the very first" }] : [];
      return json({ version: s.version, state: s.state, title: "A chat", model: "pro", effort: "high", more: !all, state_html: stateHtml(), items: [...older, ...s.items] });
    }
    if (req.method !== "POST" || !u.pathname.startsWith(`${HERE}/`)) return send("text/plain", "", 404);
    const f = Object.fromEntries(new URLSearchParams(body));
    const action = u.pathname.slice(HERE.length + 1);
    s.posts.push([action, f]);
    if (f.csrf !== "tok" || f.js !== "1") return json({ error: "csrf" }, 400);
    if (s.refuse) { const error = s.refuse; s.refuse = ""; return json({ error }, 400); }
    if (action === "upload") return setTimeout(() => json({ ok: "saved", data: `.uploads/20261217-000000-${f.filename}` }), 300);
    if (action === "send") {
      const files = f.files.split("\n").filter(Boolean).map((x) => ({ name: x.slice(25), ...(x.endsWith(".png") && { picture: `/space/s/picture/antigravity/${x.slice(9)}` }) }));
      if (s.state) { s.queued.push({ key: ++n, text: f.text, files }); bump(); } else said(f.text, files);
    } else if (action === "unqueue") { s.queued = s.queued.filter((q) => String(q.key) !== f.key); bump(); }
    else if (action === "stop") { s.state = ""; bump(); }
    else if (action === "answer") { s.asks = []; s.turn.text += " allowed"; done(); }
    json({ ok: "ok" });
  });
});
await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
const base = `http://127.0.0.1:${server.address().port}`;

const name = process.argv[2] || "chromium";
const browser = await playwright[name].launch();
const ctx = await browser.newContext({ viewport: { width: 1000, height: 760 } });
const page = await ctx.newPage();
const bad = [];
const hosts = new Set();
page.on("console", (m) => { if (["error", "warning"].includes(m.type()) && !/status of 400/.test(m.text())) bad.push(m.text()); });
page.on("pageerror", (e) => bad.push(String(e)));
page.on("request", (r) => hosts.add(new URL(r.url()).host));

let failed = 0;
const ok = (what, yes, got = "") => {
  if (!yes) failed++;
  console.log(yes ? `   ok: ${what}` : `   FAIL: ${what} ${got}`);
};
const until = async (what, test) => {
  let got;
  for (let i = 0; i < 60; i++) {
    got = await test();
    if (got === true) return ok(what, true);
    await page.waitForTimeout(100);
  }
  return ok(what, false, JSON.stringify(got));
};
const box = page.locator("#chat-text");
const say = async (text) => { await box.fill(text); await box.press("Enter"); };
const last = (role) => page.locator(`.msg.${role}`).last().innerText();
const sends = () => s.posts.filter((p) => p[0] === "send");
const view = (f) => page.$eval(".aui-viewport", f);

console.log(`== the new chat view in ${name}`);
await page.goto(base + HERE);
await until("shows the chat, at its newest message", async () =>
  (await page.locator(".msg.user").count()) === 30 && (await view((v) => v.scrollHeight - v.scrollTop - v.clientHeight)) < 5);
ok("Markdown: tables, code, bold", (await page.locator(".msg.assistant table").count()) === 30 && (await page.locator(".msg.assistant strong").count()) === 30);
ok("HTML in an answer is shown, not run", (await page.locator(".msg [onclick]").count()) === 0);
ok("a picture elsewhere is a link", (await page.locator('.msg.assistant img').count()) === 0 && (await page.locator('a[href="https://example.com/x.png"]').count()) === 30);
ok("what the agent did between two answers is one line, closed", (await page.locator("details.steps").count()) === 30 && (await page.locator("details[open]").count()) === 0
  && (await page.locator("details.steps > summary").first().innerText()).includes("3 steps"));
ok("which says that one of them failed", (await page.locator("details.steps > summary .badge.bad").count()) === 15);
await page.locator("details.steps > summary").first().click();
ok("opened, it shows them all", (await page.locator("details.steps[open] .steps-list > details.tool").count()) === 3
  && await page.locator("details.steps[open] .steps-list > details.tool").first().isVisible());
ok("a failed command says so", (await page.locator(".steps-list .badge.bad").first().textContent()).includes("1"));
await page.locator("details.steps > summary").first().click();
ok("who wrote a message", (await page.locator(".by").first().innerText()) === "alex");
ok("two things under one id both show", (await page.getByText("note one").count()) === 1 && (await page.getByText("error two").count()) === 1);
ok("the page itself does not scroll", await page.evaluate(() => document.documentElement.scrollHeight <= window.innerHeight));

await page.locator("details.steps > summary").last().click();
await say("first");
await until("a message is sent", async () => (await last("user")).includes("first"));
await page.evaluate(() => {
  const all = document.querySelectorAll(".msg.assistant strong");
  getSelection().selectAllChildren(all[all.length - 1]);
});
for (let i = 0; i < 3; i++) { word(); await page.waitForTimeout(400); }
await until("the answer comes as it is written", async () => /word\d+ word\d+ word/.test(await last("assistant")));
ok("text selected meanwhile stays selected", (await page.evaluate(() => getSelection().toString())) === "answer");
ok("a part opened stays open", (await page.locator("details[open]").count()) === 1);
await view((v) => { v.scrollTop = 0; });
word();
await page.waitForTimeout(1500);
ok("scrolled up, it stays there", (await view((v) => v.scrollTop)) < 5);
await page.locator(".aui-down").click();
await until("and goes back down", async () => (await view((v) => v.scrollHeight - v.scrollTop - v.clientHeight)) < 5);

await say("second");
await say("third");
await until("messages sent while it works are queued", async () => (await page.locator(".queued").count()) === 2);
await page.locator(".queued button").last().click();
await until("one can be taken back", async () => (await page.locator(".queued").count()) === 1);
ok("the page did not leave", new URL(page.url()).pathname === HERE);
done();
await until("and the other goes on", async () => (await last("user")).includes("second"));
await page.getByRole("button", { name: "Stop" }).click();
await until("Stop stops it", async () => s.state === "" && (await page.getByRole("button", { name: "Stop" }).count()) === 0);

await say("please ask");
await page.getByRole("button", { name: "Allow once" }).click();
await until("what it asks is answered", async () => (await last("assistant")).includes("allowed"));
ok("with the question's number", s.posts.find((p) => p[0] === "answer")[1].ask === "1");

s.refuse = "the space is stopped";
await say("keep me");
await until("a refused message says why and stays in the box", async () =>
  (await page.locator(".flash.err").count()) === 1 && (await box.inputValue()) === "keep me");
await box.fill("");

await page.locator(".model-pick").selectOption("flash");
await page.locator(".aui-foot input[type=file]").count();
const [chooser] = await Promise.all([page.waitForEvent("filechooser"), page.locator(".plus").click()]);
await chooser.setFiles([{ name: "pic.png", mimeType: "image/png", buffer: PIXEL }, { name: "a.txt", mimeType: "text/plain", buffer: Buffer.from("x") }]);
await page.locator(".att").first().waitFor();
await box.fill("look");
const before = sends().length;
await box.press("Enter");
await page.waitForTimeout(100);
ok("not sent before its files are saved", sends().length === before);
await until("files are saved", async () => (await page.locator(".primary.send").isEnabled()) === true);
await box.press("Enter");
await until("a message goes with its files", async () => {
  const f = sends().at(-1)[1];
  return f.files === ".uploads/20261217-000000-pic.png\n.uploads/20261217-000000-a.txt" || f;
});
ok("and the model chosen", sends().at(-1)[1].model === "flash" && sends().at(-1)[1].effort === "low", JSON.stringify(sends().at(-1)[1]));
await until("its picture shows", () => page.$$eval(".sent-pic img", (x) => x.length === 1 && x[0].naturalWidth === 1));
ok("its other file by name", (await page.locator(".sent-file").last().innerText()).includes("a.txt"));
// The newest message is the one a view may stretch: its parts stay one
// under another, at the right.
const parts = await page.$$eval(".msg.user", (all) => {
  const m = all.at(-1), r = (e) => e && e.getBoundingClientRect();
  const b = r(m.querySelector(".bubble")), f = r(m.querySelector(".sent-files")), p = r(m.querySelector(".sent-pic img")), w = r(m);
  return { below: f.top >= b.bottom - 1, right: Math.abs(b.right - w.right) < 3, within: p.right <= w.right + 1 && p.left >= w.left - 1,
    tight: f.height < 200, m: [w.left, w.right, w.height], b: [b.left, b.right, b.bottom], f: [f.left, f.top, f.height], p: [p.left, p.right] };
});
ok("a sent message keeps its files under its text, at the right", parts.below && parts.right && parts.within && parts.tight, JSON.stringify(parts));
done();
await page.waitForTimeout(1200);

// Safari ends a composed word with an Enter told by keyCode 229 alone.
await box.fill("你好");
const count = sends().length;
await box.evaluate((el) => {
  for (const isComposing of [true, false]) {
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", keyCode: 229, isComposing, bubbles: true, cancelable: true }));
  }
});
await page.waitForTimeout(300);
ok("Enter that ends a composed word does not send", sends().length === count && (await box.inputValue()) === "你好");
await box.press("Shift+Enter");
ok("Shift+Enter makes a new line", (await box.inputValue()) === "你好\n" && sends().length === count);
await box.press("Enter");
await until("Enter sends it", async () => sends().at(-1)[1].text.trim() === "你好");
done();

await view((v) => { v.scrollTop = 0; });
await page.getByRole("button", { name: "Load earlier messages" }).click();
await until("earlier messages load", async () => (await page.getByText("the very first").count()) === 1);

await page.setViewportSize({ width: 390, height: 700 });
await page.waitForTimeout(300);
ok("fits a phone", await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth && document.querySelector("#chat-text").getBoundingClientRect().bottom <= window.innerHeight));
ok("the page policy refused nothing; no errors", bad.length === 0, `\n${[...new Set(bad)].join("\n")}`);
ok("it talks to the hub only", hosts.size === 1, [...hosts].join(" "));
// Last: Playwright takes a picture with a style of its own, which the policy
// refuses in WebKit.
await page.screenshot({ path: `shot-${name}-phone.png` });
await page.setViewportSize({ width: 1000, height: 760 });
await page.screenshot({ path: `shot-${name}.png` });
await browser.close();
server.close();
console.log(failed ? `${failed} checks failed` : "all checks passed");
process.exit(failed ? 1 : 0);
