// Asks for the hub's address once, keeps the last few, and goes there.
// ?change=1 (the Hub menu) stays here to pick another.
(function () {
  var KEY = "hubs";
  var hubs = [];
  try { hubs = JSON.parse(localStorage.getItem(KEY) || "[]"); } catch (e) { hubs = []; }
  var form = document.getElementById("hub");
  var input = document.getElementById("url");
  var note = document.getElementById("note");
  var list = document.getElementById("recent");

  // A few words in the languages the hub speaks.
  var T = {
    "zh-TW": { lead: "你的 hub 網址，就是在瀏覽器裡開它的那個。", open: "開啟", going: "正在開啟 ", stay: "留在這裡",
      trust: "裝置必須信任 hub 的憑證：在 tailnet 上用 tailscale cert，或安裝 hub 的 CA。app 只記住網址；登入在 hub 自己的頁面上，用密碼加驗證碼或 passkey。",
      bad: "請輸入 http:// 或 https:// 開頭的網址", forget: "忘記" },
    "zh-CN": { lead: "你的 hub 地址，就是在浏览器里打开它的那个。", open: "打开", going: "正在打开 ", stay: "留在这里",
      trust: "设备必须信任 hub 的证书：在 tailnet 上用 tailscale cert，或安装 hub 的 CA。应用只记住地址；登录在 hub 自己的页面上，用密码加验证码或 passkey。",
      bad: "请输入以 http:// 或 https:// 开头的地址", forget: "忘记" },
    ja: { lead: "ブラウザで開くときの hub のアドレス。", open: "開く", going: "開いています: ", stay: "ここに留まる",
      trust: "端末が hub の証明書を信頼している必要があります（tailnet なら tailscale cert、または hub の CA をインストール）。アプリが覚えるのはアドレスだけで、サインインは hub のページでパスワードとコード、またはパスキーで行います。",
      bad: "http:// か https:// で始まるアドレスを入力してください", forget: "削除" }
  };
  var lang = (navigator.language || "en");
  var t = T[lang] || T[lang.split("-")[0]] || (lang.indexOf("zh") === 0 ? T["zh-CN"] : null);
  var say = function (k, en) { return (t && t[k]) || en; };
  if (t) {
    document.querySelectorAll("[data-t]").forEach(function (el) {
      var k = el.getAttribute("data-t");
      if (t[k] && k !== "trust") el.textContent = t[k];
      if (k === "trust" && t.trust) el.textContent = t.trust;
    });
  }

  var save = function () { localStorage.setItem(KEY, JSON.stringify(hubs.slice(0, 5))); };
  var clean = function (v) {
    v = (v || "").trim();
    if (!/^https?:\/\/[^\s/]+/i.test(v)) return null;
    try { var u = new URL(v); return u.origin + (u.pathname === "/" ? "" : u.pathname); } catch (e) { return null; }
  };
  var go = function (url) {
    hubs = [url].concat(hubs.filter(function (h) { return h !== url; }));
    save();
    window.location.href = url;
  };
  var draw = function () {
    list.innerHTML = "";
    hubs.forEach(function (h) {
      var li = document.createElement("li");
      var a = document.createElement("a");
      a.href = h; a.textContent = h;
      a.addEventListener("click", function (e) { e.preventDefault(); go(h); });
      var b = document.createElement("button");
      b.type = "button"; b.textContent = say("forget", "Forget");
      b.addEventListener("click", function () { hubs = hubs.filter(function (x) { return x !== h; }); save(); draw(); });
      li.appendChild(a); li.appendChild(b); list.appendChild(li);
    });
  };
  form.addEventListener("submit", function (e) {
    e.preventDefault();
    var u = clean(input.value);
    if (!u) { note.hidden = false; note.textContent = say("bad", "An address starting with http:// or https://"); return; }
    go(u);
  });
  draw();
  if (hubs[0]) input.value = hubs[0];
  // Straight to the last hub, unless asked to change it.
  if (hubs[0] && !/[?&]change=1/.test(location.search)) {
    note.hidden = false;
    note.textContent = say("going", "Opening ") + hubs[0] + " …";
    var stay = document.createElement("button");
    stay.type = "button"; stay.textContent = say("stay", "Stay here");
    var timer = setTimeout(function () { window.location.href = hubs[0]; }, 1200);
    stay.addEventListener("click", function () { clearTimeout(timer); note.hidden = true; stay.remove(); });
    note.after(stay);
  }
})();
