"""A broken saved session must preserve the original profile and explain recovery."""
import subprocess
import tempfile
import time
from pathlib import Path
from Xlib import X, error
from Xlib.ext import xtest

from linux_window import APP, capture, desktop, keyboard, wait_for


def main(folder):
    with desktop(folder) as (env, dpy):
        # The marker exists but there is no corresponding saved sign-in.
        env["RUNE_CREDENTIALS"] = "memory"
        profile = folder/"XDG_DATA_HOME/stremio-rune/profile.json"
        profile.parent.mkdir()
        profile.write_bytes(b"keyring-v1")
        log = folder/"run.log"

        def visible():
            for window in dpy.screen().root.query_tree().children:
                try:
                    if window.get_attributes().map_state != X.IsViewable:
                        continue
                    title = window.get_full_property(dpy.intern_atom("_NET_WM_NAME"), X.AnyPropertyType)
                    if title and b"Stremio Rune" in title.value:
                        yield window, title.value.decode()
                except error.BadWindow:
                    continue

        def select(title):
            def find():
                return next((window for window, caption in visible() if title in caption), None)
            try:
                window = wait_for(find)
            except AssertionError:
                raise AssertionError((title, [t for _,t in visible()],log.read_text()[-600:])) from None
            window.set_input_focus(X.RevertToParent, X.CurrentTime)
            dpy.sync()
            time.sleep(0.5)
            return window

        def quit_run():
            keyboard(dpy, "Control_L", "q")
            wait_for(lambda: not list(visible()))

        for launch in ["temporary", "retry"]:
            with log.open("ab") as output, subprocess.Popen([APP], cwd=folder, env=env,
                    stdout=output, stderr=output) as process:
                try:
                    window = select("Recovery")
                    window_width = window.get_geometry().width
                    capture(window, folder/(launch+".png"))
                    assert profile.read_bytes() == b"keyring-v1"
                    if launch == "retry":
                        # Simulate repair in our disposable home, leaving the test backup intact.
                        profile.rename(profile.with_suffix(".original"))
                    # Exercise the two buttons on the 720x440 recovery window.
                    geometry = window.get_geometry()
                    x = geometry.x + (352 if launch == "temporary" else 508)
                    xtest.fake_input(dpy, X.MotionNotify, x=x, y=geometry.y+311)
                    xtest.fake_input(dpy, X.ButtonPress, 1)
                    xtest.fake_input(dpy, X.ButtonRelease, 1)
                    dpy.sync()
                    assert process.wait(timeout=7) == 0, log.read_text()[-800:]
                finally:
                    if process.poll() is None:
                        process.terminate()
                label = "Temporary session" if launch == "temporary" else "Stremio Rune"
                board = select(label)
                assert board.get_geometry().width > window_width
                capture(board, folder/(launch+"-board.png"))
                quit_run()
                if launch == "temporary":
                    assert profile.read_bytes() == b"keyring-v1"
        assert "panicked" not in log.read_text()
        print("Missing-keyring notice, isolated temporary guest and retry after repair passed.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-recovery-") as tmp:
        main(Path(tmp))
