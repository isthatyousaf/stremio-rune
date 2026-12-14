"""Compare structural bounds with Stremio Web 6.2.0 and test Discover selection."""
import json
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from urllib.parse import quote

from desktop import Addon, key, run, tap
from settings import accessibility


class Catalog(Addon):
    def do_GET(self):
        if self.path.startswith("/catalog/"):
            self.send_json({"metas": [
                dict(id="rune:start", type="movie", name="First title", description="First synopsis"),
                dict(id="rune:demo", type="movie", name="Local sample", description="Selected synopsis",
                     behaviorHints={"defaultVideoId": "rune:demo"}),
            ]})
        else:
            super().do_GET()


def bounds(tree):
    return {n["key"]: n["bounds"] for n in accessibility(json.loads(tree)["accessibility"]) if "key" in n}


def matches(boxes, expected):
    # The accessibility tree rounds subpixel bounds to tenths. Allow one pixel
    # for the different font rasterizers and layout rounding.
    for label, rect in expected.items():
        actual = boxes[label]
        assert all(abs(a-b) <= 1 for a, b in zip(actual, rect, strict=True)), (label, actual, rect)


def check(folder, base):
    size = "1440x900"
    for viewport, expected in [
        (size, {"intro-logo": [599.75, 203, 240.5, 70], "email": [384, 475, 308, 46],
                "password": [384, 535, 308, 46], "login-submit": [384, 641, 308, 56],
                "facebook-login": [748, 475, 308, 56], "apple-login": [748, 545, 308, 56]}),
        ("1280x720", {"email": [304, 385, 308, 46], "password": [304, 445, 308, 46]}),
        ("1920x1080", {"email": [600, 566.75, 330, 49], "password": [600, 630.75, 330, 49]}),
        ("960x630", {"facebook-login": [250.5, 277, 459, 56], "email": [250.5, 529, 459, 46]}),
    ]:
        login = run(folder, f"layout-login-{viewport}",
                    [{"t": 0.2, "open_url": "stremio:///intro?form=login"}], 1.0, viewport)
        matches(bounds(login), expected)
    signup = [{"t": 0.15, "open_url": "stremio:///intro?form=signup"}]

    def consent(name, steps, selected):
        tree = run(folder, name, signup + steps, steps[-1]["t"] + 0.3, size)
        checks = {n["key"]: "checked" in n["states"]
                  for n in accessibility(json.loads(tree)["accessibility"])
                  if n.get("key", "").endswith("-consent")}
        assert len(checks) == 3 and {k for k, checked in checks.items() if checked} == selected, checks
        matches(bounds(tree), {"email": [384, 386, 308, 46], "login-submit": [384, 730, 308, 56]})

    # The links have their own clickable spans in the checkbox text.
    consent("signup-links", [{"t": 0.5, "x": 441, "y": 601}, {"t": 0.8, "x": 444, "y": 649}], set())
    consent("signup-required", [{"t": 0.5, "x": 398, "y": 591}, {"t": 0.8, "x": 398, "y": 641}],
            {"terms-consent", "privacy-consent"})
    consent("signup-optional", [tap(0.5, "marketing-consent")], {"marketing-consent"})
    for viewport, box in [(size, [392, 212.34, 644, 362.25]), ("960x630", [200, 247.34, 644, 362.25])]:
        preview = run(folder, f"player-preview-{viewport}",
                      [{"t": 0.2, "open_url": "stremio:///settings/player"}], 1, viewport)
        matches(bounds(preview), {"subtitle-preview": box})
    tree = run(folder, "layout-addons", [tap(0.3, "nav-addons")], 1.2, size)
    boxes = bounds(tree)
    assert "navbar-search" not in boxes
    matches(boxes, {
        "brand": [0, 0, 84, 77],
        "nav-discover": [8.4, 172.2, 67.2, 67.2],
        "account": [1349, 14, 77, 49],
        "addons-catalog": [105, 98, 210, 42],
        "addon-0": [105, 161, 1314, 158],
        "addon-0-action": [1158, 184, 238, 49],
        "addon-1": [105, 340, 1314, 158],
    })
    menu = [tap(0.3, "account")]
    boxes = bounds(run(folder, "account-menu", menu, 0.85, size))
    matches(boxes, {"menu": [1118, 77, 308, 323], "menu-settings": [1118, 176, 308, 56],
                    "menu-help": [1118, 344, 308, 56]})
    assert "menu-downloads" not in boxes
    desktop = menu + [tap(0.75, "desktop-actions")]
    tree = run(folder, "desktop-actions", desktop, 1.2, "720x480")
    assert {"menu-file", "menu-refresh", "menu-quit"} <= set(bounds(tree))
    login = run(folder, "account-login", desktop + [tap(1.2, "desktop-actions"), tap(1.6, "option-0")],
                2.1, size)
    assert "login-submit" in bounds(login)
    search = run(folder, "short-search", [{"t": 0.2, "open_url": "stremio:///search"}], 1.1, "720x480")
    hints = [n["bounds"] for n in accessibility(json.loads(search)["accessibility"])
             if n.get("name", "").startswith("You Can Search")]
    assert len(hints) == 1 and hints[0][1] >= 77, hints
    downloads = [{"t": 0.2, "open_url": "stremio:///downloads"}]
    tree = run(folder, "downloads-narrow", downloads, 1.1, "720x480")
    header = next(n["bounds"] for n in accessibility(json.loads(tree)["accessibility"])
                  if n.get("name") == "You're not logged in")
    x, y, w, h = bounds(tree)["downloads-login"]
    assert header[1] >= 77 and 0 <= x < x + w <= 720 and header[1] < y < y + h <= 480, (header, x, y, w, h)
    opened = run(folder, "downloads-login", downloads + [tap(1.0, "downloads-login")], 1.5, "720x480")
    assert "login-submit" in bounds(opened)
    manifest = base + "/manifest.json"
    route = "stremio:///discover/" + quote(manifest, safe="") + "/movie/test"
    select = [{"t": 0.2, "open_url": manifest}, tap(0.95, "addon-install"),
              {"t": 1.45, "open_url": route}, tap(2.25, "discover-1")]
    tree = run(folder, "layout-preview", select, 2.8, size)
    assert "Selected synopsis" in tree and "First synopsis" not in tree
    matches(bounds(tree), {
        "navbar-search": [478.5, 15.75, 420, 45.5],
        "discover-1": [282.4, 161, 170.4, 292.46],
        "preview-1": [1055, 119, 329, 620],
        "preview-show": [1276, 788, 108, 56],
    })
    tree = run(folder, "select-twice", select+[tap(2.65, "discover-1")], 3.4, size)
    assert "Local sample" in tree and "stream-0" in tree and "discover-grid" not in tree
    tree = run(folder, "compact-preview", select, 2.7, "960x630")
    assert "discover-sheet" in bounds(tree) and "Selected synopsis" in tree
    tree = run(folder, "dismiss-preview", select+[key(2.7, "Escape")], 3.2, "960x630")
    assert "discover-grid" in bounds(tree) and "discover-sheet" not in bounds(tree)
    compact = select[:-1] + [tap(2.2, "discover-filters"), tap(2.5, "discover-filter-1"),
                            {"t": 2.7, "type": "tap", "key": "filter-search"},
                            {"t": 2.9, "type": "type", "text": "Local sam", "every": 0.01}]
    choices = run(folder, "filter-search", compact, 3.3, "960x630")
    labels = [k for k in bounds(choices) if k.startswith("filter-option-")]
    assert len(labels) == 1 and "Local samples" in choices, labels
    applied = run(folder, "filter-close", compact + [tap(3.3, labels[0]), tap(3.6, "filters-done")],
                  3.9, "960x630")
    assert "discover-filter-sheet" not in bounds(applied) and "discover-grid" in bounds(applied)
    matches(bounds(applied), {"discover-filters": [845.1, 98, 93.9, 45.5]})
    narrow_addons = run(folder, "addons-compact", [tap(0.3, "nav-addons")], 1.2, "960x630")
    assert "addons-catalog" in bounds(narrow_addons) and "addons-type" in bounds(narrow_addons)
    assert "nav-settings" not in bounds(narrow_addons)
    settings = run(folder, "compact-settings", [{"t": 0.3, "open_url": "stremio:///settings"}],
                   1.1, "960x630")
    matches(bounds(settings), {"settings-account": [200, 91, 644, 59.5],
                               "settings-interface": [200, 263.89, 644, 59.5],
                               "settings-streaming": [200, 555.78, 644, 59.5]})
    print("Verified desktop bounds, Discover previews, compact filters and narrow-window dismissal.")


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), Catalog) as server:
        server.base = f"http://127.0.0.1:{server.server_port}"
        server.hits = []
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory(prefix="rune-layout-") as tmp:
                check(Path(tmp), server.base)
        finally:
            server.shutdown()
