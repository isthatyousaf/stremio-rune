#!/usr/bin/env python3
"""Render a saved copy of Stremio Web with an offline, disposable Chromium profile."""

import argparse
import json
from pathlib import Path
import re
from urllib.parse import urlsplit

from playwright.sync_api import sync_playwright

ROUTES = {
    "board": "",
    "discover": "discover",
    "library": "library",
    "calendar": "calendar",
    "addons": "addons",
    "downloads": "downloads",
    "search": "search",
    "detail": "detail/series/tt0903747",
    "episode": "detail/series/tt0903747/tt0903747:1:1",
    "settings": "settings",
    "settings-player": "settings/player",
    "settings-streaming": "settings/streaming",
    "settings-integrations": "settings/integrations",
    "settings-account": "settings/account",
    "settings-device": "settings/device",
    "settings-shortcuts": "settings/shortcuts",
    "settings-help": "settings/help",
    "account-menu": "",
    "signup": "intro?form=signup",
    "login": "intro?form=login",
}

# Store CSS boxes as a second source of evidence for automated layout assertions.
BOUNDS = """() => [...document.querySelectorAll('body *')].flatMap(el => {
    const b = el.getBoundingClientRect(), r = x => Math.round(x * 100) / 100
    if (!b.width || !b.height || b.bottom < 0 || b.right < 0 ||
        b.x > window.innerWidth || b.y > window.innerHeight) return []
    const cs = getComputedStyle(el)
    return [[el.nodeName, el.className?.baseVal || el.className || '',
             [r(b.x),r(b.y),r(b.width),r(b.height)],
             [cs.fontSize,cs.fontWeight,cs.lineHeight,cs.color,cs.backgroundColor],
             (el.firstChild?.nodeType === 3 ? el.firstChild.nodeValue : '').substring(0,110)]]
})"""


def serve(root, route):
    url = urlsplit(route.request.url)
    if url.hostname == "reference.invalid":
        base = root
    elif url.hostname and url.hostname not in (".", ".."):
        base = root / "fixture" / url.hostname
    else:
        route.abort()
        return
    path = (base / (url.path.lstrip("/") or "index.html")).resolve()
    if (root in path.parents and base in path.parents and path.is_file()
            and route.request.method in ("GET", "HEAD")):
        route.fulfill(path=path, headers={"Access-Control-Allow-Origin": "*"})
    else:
        route.abort()


def capture(browser, root, size, pages):
    w, h = map(int, size.split("x"))
    ctx = browser.new_context(viewport={"width": w, "height": h}, device_scale_factor=1,
                              locale="en-US", offline=True, service_workers="block")
    ctx.route("**/*", lambda route: serve(root, route))
    page = ctx.new_page()
    page.goto("https://reference.invalid/", timeout=15000)
    page.wait_for_timeout(1300)
    dismiss = page.get_by_text(re.compile("^Don['’]t show again$"))
    if dismiss.count():
        dismiss.first.click(timeout=2000)
    for name in pages:
        page.evaluate("route => location.hash = '#/' + route", ROUTES[name])
        page.wait_for_timeout(1300)
        page.evaluate("() => document.fonts.ready")
        if name in ("signup", "login"):
            # The previous form's scroll position can survive a change of form.
            page.evaluate("""() => document.querySelectorAll('body *').forEach(el => {
                if (el.scrollTop !== 0) el.scrollTop = 0
            })""")
            page.wait_for_timeout(300)
        if name == "account-menu":
            page.mouse.click(w - 68, 38)
            page.mouse.move(1, 1)
            page.wait_for_timeout(400)
        content = page.locator("body").inner_text().strip()
        if not content or "Page not found!" in content or "Streaming server is not available." in content:
            raise RuntimeError(f"Missing reference page for {name} at {size}")
        output = root / f"web-{name}-{size}"
        page.screenshot(path=output.with_suffix(".png"))
        output.with_suffix(".json").write_text(json.dumps(page.evaluate(BOUNDS), ensure_ascii=False))
        print(output.name, flush=True)
        if name == "account-menu":
            page.keyboard.press("Escape")
    ctx.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path, help="Directory with index.html, assets and fixture/")
    parser.add_argument("--chromium", help="Path to a local Chromium executable")
    parser.add_argument("--sizes", default="1440x900")
    parser.add_argument("--pages", nargs="+", choices=ROUTES)
    args = parser.parse_args()
    root = args.reference.resolve()
    if not (root / "index.html").is_file() or not (root / "fixture").is_dir():
        parser.error("Supply an offline Web build and a fixture directory")
    sizes = args.sizes.split(",")
    if any(not re.fullmatch(r"[1-9]\d{2,3}x[1-9]\d{2,3}", size) for size in sizes):
        parser.error("Use sizes such as 1440x900,1280x720")
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True, chromium_sandbox=True, executable_path=args.chromium)
        try:
            for size in sizes:
                capture(browser, root, size, args.pages or ROUTES)
        finally:
            browser.close()


if __name__ == "__main__":
    main()
