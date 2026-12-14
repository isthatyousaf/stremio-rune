"""Check Linux media controls via playerctl on a private D-Bus session and X display."""
from Xlib import X, XK
from Xlib.ext import xtest
import subprocess
import tempfile
import time
from pathlib import Path

from linux_window import APP, app, desktop, wait_for
import window_clip


def main(folder):
    first = folder/"First.mp4"
    second = folder/"Second.mp4"
    window_clip.create(first)
    second.hardlink_to(first)
    with desktop(folder) as (env, dpy), app(folder, env, dpy, first.name):
        assert env["DBUS_SESSION_BUS_ADDRESS"] == f"unix:path={folder}/bus"

        def control(*command, optional=False):
            result = subprocess.run(["playerctl", "-p", "stremio_rune", *command],
                                    capture_output=True, text=True, env=env, timeout=5)
            if not optional and result.returncode:
                raise AssertionError((command, result.stderr))
            return result.stdout.strip()

        def call(method, *values):
            result = subprocess.check_output([
                "gdbus", "call", "--session", "--dest", "org.mpris.MediaPlayer2.stremio_rune",
                "--object-path", "/org/mpris/MediaPlayer2", "--method", method, *values
            ], text=True, env=env, timeout=4)
            return result.strip()

        def rate():
            return call("org.freedesktop.DBus.Properties.Get", "org.mpris.MediaPlayer2.Player", "Rate")

        wait_for(lambda: control("status", optional=True) == "Playing")
        wait_for(lambda: float(control("position")) > 0.1)
        assert control("metadata", "xesam:title") == first.name
        assert "xesam:url" not in control("metadata")
        track = control("metadata", "mpris:trackid").strip("'")
        assert track.startswith("/org/stremio/Rune/track/")
        control("pause")
        wait_for(lambda: control("status") == "Paused")
        pos = float(control("position"))
        time.sleep(0.3)
        assert abs(float(control("position"))-pos)<0.1
        control("position", "10")
        wait_for(lambda: abs(float(control("position")) - 10) < 0.3)
        control("volume", "0.35")
        wait_for(lambda: abs(float(control("volume")) - 0.35) < 0.02)
        call("org.freedesktop.DBus.Properties.Set", "org.mpris.MediaPlayer2.Player", "Rate", "<1.5>")
        wait_for(lambda: "<1.5>" in rate())
        control("play")
        wait_for(lambda: float(control("position")) > 10.5)
        space = dpy.keysym_to_keycode(XK.string_to_keysym("space"))
        xtest.fake_input(dpy, X.KeyPress, space)
        dpy.sync()
        try:
            wait_for(lambda: "<2.0>" in rate(), seconds=3)
        finally:
            xtest.fake_input(dpy, X.KeyRelease, space)
            dpy.sync()
        wait_for(lambda: "<1.5>" in rate())
        assert control("status") == "Playing"
        subprocess.run([APP, second.name], cwd=folder, env=env, check=True, timeout=7)
        wait_for(lambda: control("metadata", "xesam:title", optional=True) == second.name)
        wait_for(lambda: control("status") == "Playing")
        assert control("metadata", "mpris:trackid").strip("'") != track
        call("org.mpris.MediaPlayer2.Player.SetPosition", track, "17000000")
        time.sleep(0.3)
        assert float(control("position")) < 5, "A stale seek moved the new movie"
        control("stop")
        wait_for(lambda: control("status", optional=True) == "")
        print("MPRIS metadata, transport, rate, volume, track changes, stale seek and stop passed.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-media-") as directory:
        main(Path(directory))
