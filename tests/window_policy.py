"""Verify close-to-minimize, explicit quit, and keyboard-only native navigation."""
from pathlib import Path
import json
import tempfile
import time

from Xlib import X
from Xlib.ext import xtest
from desktop import run
from linux_window import app, capture, close_window, desktop, keyboard, wait_for


def center(node, key):
    if node.get("key") == key:
        x, y, w, h = node["bounds"]
        return round(x + w/2), round(y + h/2)
    for item in node.get("children", []):
        result = center(item, key)
        if result:
            return result
    return None


def main(folder):
    route = "stremio:///settings/device"
    # Use Rune's own accessibility coordinates so the test also follows font/layout changes.
    snapshot = json.loads(run(folder, "device", [{"t": 0.2, "open_url": route}], 1.2, "1440x900"))
    x, y = center(snapshot["accessibility"], "quit-close")
    with desktop(folder) as (env, dpy):
        profile = folder/"XDG_DATA_HOME/stremio-rune/profile.json"
        with app(folder, env, dpy, route, quit_by_key=True) as window:
            time.sleep(1.35)
            geometry = window.get_geometry()
            assert (geometry.width, geometry.height) == (1440, 900)
            xtest.fake_input(dpy, X.MotionNotify, x=x, y=y)
            xtest.fake_input(dpy, X.ButtonPress, 1)
            xtest.fake_input(dpy, X.ButtonRelease, 1)
            dpy.sync()
            wait_for(lambda: profile.is_file() and not json.loads(profile.read_text())["settings"]["quitOnClose"])
            first = capture(window, folder/"settings.png")
            keyboard(dpy, "Control_L", "g")
            time.sleep(0.35)
            assert capture(window, folder/"guide.png") != first
            keyboard(dpy, "Escape")
            time.sleep(0.35)
            # Observe the ICCCM minimize request. Xvfb has no desktop window manager.
            dpy.screen().root.change_attributes(event_mask=X.SubstructureNotifyMask)
            atom = dpy.intern_atom("WM_CHANGE_STATE")
            close_window(window, dpy)

            def requested_iconification():
                while dpy.pending_events():
                    event = dpy.next_event()
                    if event.type == X.ClientMessage and event.client_type == atom:
                        return event.data[1][0] == 3
                return False

            wait_for(requested_iconification)
        assert "panicked" not in (folder/"desktop.log").read_text()
        print("Window requested minimize, persisted the preference, and quit on Ctrl+Q.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-policy-") as tmp:
        main(Path(tmp))
