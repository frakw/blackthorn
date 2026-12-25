#!/usr/bin/env python3
"""Signs in to a demo hub's web UI and saves screenshots of its pages.

    shoot.py URL USER PASSWORD OUTDIR WEB_CHAT NAS_CHAT CODEX_CHAT -- TOTP-COMMAND...

TOTP-COMMAND prints a current authenticator code. With SHOTS_WEBKIT=1 it
also takes pictures in WebKit (Safari's engine) of the places whose layout
broke there before, as webkit-*.png.
"""
import os
import subprocess
import sys
import time

from playwright.sync_api import sync_playwright

url, user, password, out, web_chat, nas_chat, codex_chat = sys.argv[1:8]
totp_cmd = sys.argv[sys.argv.index("--") + 1:]


def code():
    # A fresh 30-second window, so the code is not one already used.
    time.sleep(31 - int(time.time()) % 30)
    return subprocess.check_output(totp_cmd, text=True).strip()


def sign_in(page):
    page.goto(url + "/login")
    page.fill('input[name="user"]', user)
    page.fill('input[name="password"]', password)
    page.fill('input[name="code"]', code())
    # Sent again a moment later, as a password manager and a click can do
    # between them: the hub gets it once, and the start page stays.
    sent = []
    page.on("request", lambda r: sent.append(r.url) if r.method == "POST" and r.url == url + "/login" else None)
    page.evaluate("""() => {
        const f = document.querySelector('form:has(input[name="password"])');
        setTimeout(() => f.requestSubmit(), 100);
        f.querySelector('button.primary').click();
    }""")
    page.wait_for_url(url + "/")
    if len(sent) != 1:
        sys.exit(f"the login was sent {len(sent)} times")
    page.goto(url + "/login")
    if page.url != url + "/":
        sys.exit(f"logged in, the login page stays: {page.url}")


def unlock(page, chat_path):
    """Unlocks this browser for chats and approvals (password and code)."""
    page.goto(url + "/spaces")
    token = page.locator('input[name="csrf"]').first.get_attribute("value")
    r = page.request.post(url + chat_path + "/unlock",
                          form={"csrf": token, "password": password, "code": code()},
                          max_redirects=0)
    print("unlock:", r.status, r.headers.get("location", ""))


def shot(page, path, name, full=False, settle=1500, element=None, before=None):
    page.goto(url + path)
    page.wait_for_load_state("networkidle")
    if before:
        before(page)
    page.wait_for_timeout(settle)
    if element:
        page.locator(element).first.screenshot(path=f"{out}/{name}.png")
    else:
        page.screenshot(path=f"{out}/{name}.png", full_page=full)
    print("saved", name)


PAGES = ["/", "/spaces", "/chats", "/hosts", "/approvals", "/settings", "/account",
         "/space/web-claude", "/space/nas-claude", "/space/ci-codex", "/host/web-01"]


def wider(page, path):
    # None, or how a page is wider than its window, and what sticks out.
    page.goto(url + path)
    page.wait_for_load_state("networkidle")
    return page.evaluate("""() => {
        const w = document.documentElement.clientWidth;
        const full = document.documentElement.scrollWidth;
        if (full <= w + 1) return null;
        const out = [...document.querySelectorAll('body *')]
            .map(e => [e.getBoundingClientRect().right, e])
            .filter(([r, e]) => r > w + 1 && !e.closest('svg'))
            .sort((a, b) => b[0] - a[0]).slice(0, 6)
            .map(([r, e]) => `${e.tagName.toLowerCase()}${e.className && e.className.baseVal === undefined ? '.' + String(e.className).replace(/ /g, '.') : ''} to ${Math.round(r)}`);
        return `${full} px in a window of ${w}: ${out.join('; ')}`;
    }""")


def widths(page, what, must):
    # No page scrolls sideways. On a laptop that fails the run; on a phone
    # it is reported, until the phone pages are done.
    bad = 0
    for path in PAGES:
        w = wider(page, path)
        if w:
            bad += 1
            print(f"::{'error' if must else 'warning'}::{what}: {path} is {w}")
    print(f"{what}: {len(PAGES) - bad} of {len(PAGES)} pages fit their window")
    return bad if must else 0


def fit(page):
    # A taller map than a laptop screen gives it, for the whole picture.
    page.evaluate("document.querySelector('.graph-wrap').style.height = '1150px';"
                  "document.querySelector('.top').style.position = 'static'")
    page.wait_for_timeout(500)
    page.locator('button[data-map="fit"]').click()


def webkit(p):
    """Pictures in WebKit. A step that fails is reported (as a GitHub
    warning) and the others still run, so the pictures can be looked at."""
    wk = p.webkit.launch()
    # Signed in afresh: WebKit may not take Chromium's cookies as they are.
    ctx = wk.new_context(viewport={"width": 1280, "height": 800},
                         device_scale_factor=2, color_scheme="light")
    page = ctx.new_page()
    chat = f"/space/web-claude/claude/chat/{web_chat}"

    def model_menu(pg):
        btn = pg.locator("#model-btn")
        if btn.count() == 0 or not btn.is_visible():
            print(f"::warning::webkit: no model button on {pg.url}")
            return
        btn.click()

    def short_then_menu(pg):
        pg.evaluate("document.getElementById('chat-log').innerHTML = ''")
        model_menu(pg)

    def go_on(pg):
        # Continue the chat, so it runs and its page has the composer.
        pg.on("dialog", lambda d: d.accept())
        form = pg.locator(f'form[action$="/chat-open"]:has(input[value="{web_chat}"])')
        if form.count() == 0:
            form = pg.locator('form[action$="/chat-open"]')
        form.first.locator("button").click()
        pg.wait_for_load_state("networkidle")
        pg.wait_for_timeout(4000)

    def measure(pg):
        # Where the header's items sit, to tell why one sits lower.
        got = pg.evaluate("""() => Array.from(document.querySelectorAll('.me > *, .me button'))
            .map(e => { const r = e.getBoundingClientRect(), c = getComputedStyle(e);
              return `${e.tagName}.${e.className}:${(e.textContent||'').trim().slice(0,8)} y=${r.y.toFixed(1)} h=${r.height.toFixed(1)}`
                + ` disp=${c.display} m=${c.marginTop}/${c.marginBottom} p=${c.paddingTop}/${c.paddingBottom}`
                + ` lh=${c.lineHeight} fs=${c.fontSize} va=${c.verticalAlign} as=${c.alignSelf}`; })
            .join(' | ')""")
        print(f"::warning::webkit header: {got}")

    steps = [
        ("sign in", lambda: sign_in(page)),
        ("unlock", lambda: unlock(page, chat)),
        # The header (Log out), a space's chats (Continue, Stop, Delete).
        ("space", lambda: shot(page, "/space/web-claude", "webkit-space", full=True, before=measure)),
        ("chats", lambda: shot(page, "/chats", "webkit-chats", full=True)),
        ("continue", lambda: shot(page, "/space/web-claude", "webkit-space-running", full=True, before=go_on)),
        # A chat's model menu, on a long chat and on a short one (where it
        # must open downward).
        ("menu", lambda: shot(page, chat, "webkit-chat-menu", before=model_menu)),
        ("short menu", lambda: shot(page, chat, "webkit-chat-short-menu", before=short_then_menu)),
        ("composer", lambda: shot(page, chat, "webkit-chat-foot", element="#composer")),
        ("machine", lambda: shot(page, "/host/web-01", "webkit-machine", full=True)),
        ("new space", lambda: shot(page, "/spaces", "webkit-new-space", element="details.card.add",
                                   before=new_space)),
    ]
    if codex_chat != "none":
        steps.append(("codex", lambda: shot(page, f"/space/ci-codex/codex/chat/{codex_chat}",
                                            "webkit-codex", settle=2500)))
        steps.append(("new view", lambda: shot(page, f"/space/ci-codex/codex/chat/{codex_chat}",
                                               "webkit-codex-new-view", settle=2500,
                                               before=lambda p: p.locator('button[name="view"]').click())))
    for name, step in steps:
        try:
            step()
        except Exception as e:  # noqa: BLE001 - reported, the rest go on
            first = str(e).strip().splitlines()[0] if str(e).strip() else type(e).__name__
            print(f"::warning::webkit {name}: {first}")
            try:
                page.screenshot(path=f"{out}/webkit-failed-{name.replace(' ', '-')}.png")
            except Exception:  # noqa: BLE001
                pass
    wk.close()



CAPTION = """t => {
  let c = document.getElementById('promo-cap');
  if (!c) {
    c = document.createElement('div');
    c.id = 'promo-cap';
    c.style.cssText = 'position:fixed;left:50%;bottom:30px;transform:translateX(-50%);z-index:9999;' +
      'background:rgba(16,22,19,.9);color:#fff;font:600 22px system-ui,sans-serif;padding:12px 24px;' +
      'border-radius:12px;max-width:82%;text-align:center;box-shadow:0 8px 28px rgba(0,0,0,.35)';
    document.body.appendChild(c);
  }
  c.textContent = t;
}"""


def films(browser, state):
    """The promo videos: the animation (site/promo.html), and the real UI
    with captions. Saved as promo-*.webm (the workflow makes them MP4)."""
    size = {"width": 1280, "height": 720}
    tmp = os.path.join(out, ".video")
    site = "file://" + os.path.abspath(os.path.join(os.path.dirname(__file__), "../../site/promo.html"))
    ctx = browser.new_context(viewport=size, record_video_dir=tmp, record_video_size=size)
    page = ctx.new_page()
    page.goto(site + "?once")
    page.wait_for_function("document.body.dataset.done === '1'", timeout=90000)
    video = page.video
    ctx.close()
    video.save_as(f"{out}/promo-animated.webm")
    print("saved promo-animated")

    ctx = browser.new_context(viewport=size, record_video_dir=tmp, record_video_size=size,
                              storage_state=state, bypass_csp=True, color_scheme="light")
    page = ctx.new_page()

    def scene(path, text, wait=4000, then=None):
        page.goto(url + path)
        page.wait_for_load_state("networkidle")
        page.evaluate(CAPTION, text)
        if then:
            then()
        page.wait_for_timeout(wait)

    def scroll(px):
        def go():
            for _ in range(8):
                page.mouse.wheel(0, px / 8)
                page.wait_for_timeout(180)
        return go

    def type_message():
        box = page.locator("#chat-text")
        if box.count():
            box.first.click()
            page.keyboard.type("Check the disk space on web-01 and clean old logs", delay=45)

    scene("/", "The map: your machines, and the spaces that may reach them", 4500)
    scene("/spaces", "A space: one agent, the machines you give it, and how far it may go", 4000, scroll(500))
    scene("/space/web-claude", "Its page: chats, a live terminal, its machines and logins", 4000, scroll(700))
    scene(f"/space/web-claude/claude/chat/{web_chat}", "Chat from any browser: answers, tools and edits as they come",
          2500, type_message)
    scene("/approvals", "Root on approval: each command waits for you to press Approve", 3500)
    scene(f"/space/ci-codex/codex/chat/{codex_chat}", "Codex and Antigravity too, behind the hub's bridge", 3500)
    scene("/host/web-01", "Every machine: the logins it has for each space, and its keys", 3500, scroll(500))
    scene("/", "blackthorn · open source · blackthorn.frakw.work", 3000)
    video = page.video
    ctx.close()
    video.save_as(f"{out}/promo-ui.webm")
    print("saved promo-ui")
    import shutil
    shutil.rmtree(tmp, ignore_errors=True)


with sync_playwright() as p:
    browser = p.chromium.launch()
    desk = browser.new_context(viewport={"width": 1440, "height": 900},
                               device_scale_factor=2, color_scheme="light")
    page = desk.new_page()
    sign_in(page)
    unlock(page, f"/space/web-claude/claude/chat/{web_chat}")
    shot(page, "/", "map", element="section.graph-card", before=fit)
    shot(page, "/spaces", "spaces")
    shot(page, f"/space/web-claude/claude/chat/{web_chat}", "chat", settle=2500)
    shot(page, "/approvals", "approvals")
    shot(page, "/host/web-01", "machine", element='section.card:has(h2:text-is("Logins"))')
    shot(page, "/chats", "chats")
    too_wide = widths(page, "laptop", True)

    def new_space(pg):
        # The form open, both agents ticked and their options shown.
        pg.evaluate("document.querySelector('details.card.add').open = true")
        pg.check('input[name="agent-codex"]')
        pg.evaluate("document.querySelectorAll('details[data-agent]').forEach(d => d.open = true)")
        pg.fill('input[name="name"]', "Web Claude")
    shot(page, "/spaces", "new-space", element="details.card.add", before=new_space)

    dark = browser.new_context(viewport={"width": 1440, "height": 900},
                               device_scale_factor=2, color_scheme="dark",
                               storage_state=desk.storage_state())
    page = dark.new_page()
    shot(page, "/", "map-dark", element="section.graph-card", before=fit)

    phone = browser.new_context(viewport={"width": 390, "height": 844},
                                device_scale_factor=3, is_mobile=True, has_touch=True,
                                color_scheme="light", storage_state=desk.storage_state())
    page = phone.new_page()
    shot(page, f"/space/nas-claude/claude/chat/{nas_chat}", "phone-approve", settle=2500)
    shot(page, "/spaces", "phone-spaces")
    too_wide += widths(page, "phone", True)
    shot(page, "/", "phone-map", full=True)
    shot(page, "/chats", "phone-chats", full=True)
    shot(page, "/space/web-claude", "phone-space", full=True)
    shot(page, "/settings", "phone-settings", full=True)

    # Other languages, as a browser asking for them gets the pages.
    for lang in ("zh-TW", "fr", "de"):
        ctx = browser.new_context(viewport={"width": 1440, "height": 900},
                                  device_scale_factor=1, color_scheme="light",
                                  extra_http_headers={"Accept-Language": lang},
                                  storage_state=desk.storage_state())
        page = ctx.new_page()
        shot(page, "/", f"lang-{lang}-map", full=True, before=fit)
        shot(page, "/spaces", f"lang-{lang}-spaces", full=True)
        shot(page, "/space/web-claude", f"lang-{lang}-space", full=True)
        shot(page, f"/space/nas-claude/claude/chat/{nas_chat}", f"lang-{lang}-chat", settle=2500)
        shot(page, "/settings", f"lang-{lang}-settings", full=True)
        shot(page, "/account", f"lang-{lang}-account", full=True)

    films(browser, desk.storage_state())

    # The website's diagram, light and dark.
    site = "file://" + os.path.abspath(os.path.join(os.path.dirname(__file__), "../../site/index.html"))
    for scheme in ("light", "dark"):
        ctx = browser.new_context(viewport={"width": 1100, "height": 900},
                                  device_scale_factor=2, color_scheme=scheme)
        page = ctx.new_page()
        page.goto(site + "#how")
        page.wait_for_timeout(500)
        page.locator("figure.arch-wrap").screenshot(path=f"{out}/site-arch-{scheme}.png")
        print("saved site-arch-" + scheme)
    browser.close()

    if os.environ.get("SHOTS_WEBKIT") == "1":
        webkit(p)

    if too_wide:
        sys.exit(f"{too_wide} pages scroll sideways on a laptop")

