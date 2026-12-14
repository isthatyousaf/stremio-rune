"""Exercise native add-on management with a configured loopback manifest."""
from http.server import ThreadingHTTPServer
from pathlib import Path
import tempfile
import threading
from desktop import Addon, key, run, tap

PRIVATE = "private-config-test"


class Configured(Addon):
    def do_GET(self):
        if self.path != f"/{PRIVATE}/manifest.json":
            self.send_error(404)
            return
        self.server.hits += 1
        if self.server.mode == "retry" and self.server.hits == 1:
            self.send_error(404)
            return
        new = self.server.mode == "upgrade" and self.server.hits > 1
        watch = self.server.mode != "upgrade" or new
        self.send_json(dict(
            id="org.example.guest", version="1.1.0" if new else "1.0.0",
            name="Runeflix", description="Offline management test", types=["movie"],
            catalogs=[], resources=["stream", "player"] if watch else ["stream"],
            behaviorHints={"configurable": True},
        ))


def enter(t, text):
    return {"t": t, "type": "type", "text": text, "every": 0.003}


def check(folder, server):
    url = f"http://127.0.0.1:{server.server_port}/{PRIVATE}/manifest.json"
    paste = [tap(0.25, "search"), enter(0.55, url + "/"), key(1.05, "Enter")]
    install = paste + [tap(1.65, "addon-trust"), tap(1.95, "addon-install"),
                       tap(2.3, "addons-search"), enter(2.6, "runeflix")]
    add = [tap(0.25, "nav-addons"), tap(0.55, "addons-add"), enter(0.85, url), tap(1.45, "addon-submit")]
    server.mode = "regular"
    server.hits = 0
    tree = run(folder, "watch-permission", paste + [tap(1.7, "addon-install")], 2.1)
    assert "addon-trust" in tree and "addon-install" in tree and PRIVATE not in tree
    tree = run(folder, "share", install + [tap(3.05, "addon-0-share")], 3.45)
    assert "addon-share" in tree and "Runeflix" in tree and PRIVATE not in tree
    assert "addon-share-warning" in tree and "full configured URL" in tree
    assert "addon-1-action" not in tree and "…/manifest.json" in tree
    tree = run(folder, "uninstall", install + [tap(3.05, "addon-0-action"), tap(3.75, "addon-uninstall")], 4.2)
    assert "No addons match your search." in tree and "Runeflix" not in tree
    server.mode = "upgrade"
    server.hits = 0
    upgraded = add + [tap(2.1, "addon-install"), tap(2.55, "addons-search"), enter(2.9, "runeflix"),
                      tap(3.4, "addon-0"), tap(4.05, "addon-trust"), tap(4.45, "addon-upgrade")]
    tree = run(folder, "upgrade", upgraded, 5)
    assert server.hits >= 2 and "v.1.1.0" in tree and "addon-details" not in tree
    server.mode = "retry"
    server.hits = 0
    tree = run(folder, "retry", add + [tap(2.05, "addon-retry")], 2.9, "900x720")
    assert server.hits >= 2 and "addon-trust" in tree and "addon-failed" not in tree
    assert PRIVATE not in tree and "Runeflix" in tree
    tree = run(folder, "invalid", add[:2]+[enter(0.9, "wrong"), tap(1.25, "addon-submit")], 1.65)
    assert "valid addon URL" in tree and "addon-url" in tree
    print("Verified add-on links, trust, install, search, share, uninstall, upgrade and retry.")


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), Configured) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory(prefix="rune-addons-") as tmp:
                check(Path(tmp), server)
        finally:
            server.shutdown()
