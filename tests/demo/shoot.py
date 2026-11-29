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
    page.click('form:has(input[name="password"]) button.primary')
    page.wait_for_url(url + "/")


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


def fit(page):
    # A taller map than a laptop screen gives it, for the whole picture.
    page.evaluate("document.querySelector('.graph-wrap').style.height = '1150px';"
                  "document.querySelector('.top').style.position = 'static'")
    page.wait_for_timeout(500)
    page.locator('button[data-map="fit"]').click()


with sync_playwright() as p:
    browser = p.chromium.launch()
    desk = browser.new_context(viewport={"width": 1440, "height": 900},
                               device_scale_factor=2, color_scheme="light")
    page = desk.new_page()
    sign_in(page)
    unlock(page, f"/space/web-claude/chat/{web_chat}")
    shot(page, "/", "map", element="section.graph-card", before=fit)
    shot(page, "/spaces", "spaces")
    shot(page, f"/space/web-claude/chat/{web_chat}", "chat", settle=2500)
    shot(page, "/approvals", "approvals")
    shot(page, "/host/web-01", "machine", element='section.card:has(h2:text-is("Logins"))')
    shot(page, "/chats", "chats")

    dark = browser.new_context(viewport={"width": 1440, "height": 900},
                               device_scale_factor=2, color_scheme="dark",
                               storage_state=desk.storage_state())
    page = dark.new_page()
    shot(page, "/", "map-dark", element="section.graph-card", before=fit)

    phone = browser.new_context(viewport={"width": 390, "height": 844},
                                device_scale_factor=3, is_mobile=True, has_touch=True,
                                color_scheme="light", storage_state=desk.storage_state())
    page = phone.new_page()
    shot(page, f"/space/nas-claude/chat/{nas_chat}", "phone-approve", settle=2500)
    shot(page, "/spaces", "phone-spaces")
    browser.close()

    if os.environ.get("SHOTS_WEBKIT") == "1":
        wk = p.webkit.launch()
        # Signed in afresh: WebKit may not take Chromium's cookies as they are.
        ctx = wk.new_context(viewport={"width": 1280, "height": 800},
                             device_scale_factor=2, color_scheme="light")
        page = ctx.new_page()
        sign_in(page)
        unlock(page, f"/space/web-claude/chat/{web_chat}")
        # The header (Log out), a space's chats (Continue, Stop, Delete).
        shot(page, "/space/web-claude", "webkit-space", full=True)
        # A chat's model menu, on a long chat and on a short one (where it
        # must open downward).
        chat = f"/space/web-claude/chat/{web_chat}"

        def model_menu(pg):
            btn = pg.locator("#model-btn")
            if btn.count() == 0 or not btn.is_visible():
                print("no model button on", pg.url)
                return
            btn.click()

        def short_then_menu(pg):
            pg.evaluate("document.getElementById('chat-log').innerHTML = ''")
            model_menu(pg)

        shot(page, chat, "webkit-chat-menu", before=model_menu)
        shot(page, chat, "webkit-chat-short-menu", before=short_then_menu)
        shot(page, chat, "webkit-chat-foot", element="#composer")
        if codex_chat != "none":
            shot(page, f"/space/ci-codex/codex/{codex_chat}", "webkit-codex", settle=2500)
        shot(page, "/host/web-01", "webkit-machine", full=True)
        wk.close()
