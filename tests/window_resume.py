"""Verify native quit and resume through a local add-on and a private X11 session."""
import base64
import http.client
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import tempfile
import threading
import time
from urllib.parse import quote
import zlib

from Xlib import X
from Xlib.ext import xtest

from desktop import Addon, run
from linux_window import APP, app, desktop, keyboard, wait_for
from window_clip import create
from window_policy import center


class DelayedMovie(Addon):
    """Leave the old seek blocked and make the explicit reload take over two seconds."""
    def do_GET(self):
        name = self.path[1:]
        srv = self.server
        if name == "slow.mpd":
            if srv.blocked.is_set():
                srv.reloading.set()
                srv.reopen.wait(12)
            self.respond(srv.media[name], "application/dash+xml")
        elif name == "chunk-stream0-00003.m4s":
            data = srv.media[name]
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data[:16384])
            self.wfile.flush()
            srv.blocked.set()
            srv.finish.wait(25)
        elif name in srv.media:
            self.respond(srv.media[name], "video/mp4")
        else:
            super().do_GET()


def create_segments(folder, server):
    folder.mkdir()
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i",
                    "testsrc2=duration=20:size=384x216:rate=30,"
                    "drawbox=150:80:80:60:color=red:t=fill,"
                    "drawbox=150:80:80:60:color=blue:t=fill:enable='gte(t,14)'",
                    "-c:v", "libx264", "-preset", "ultrafast", "-g", "60",
                    "-f", "dash", "-seg_duration", "2", "-use_timeline", "0",
                    folder/"slow.mpd"], check=True, timeout=15)
    server.media = {p.name: p.read_bytes() for p in folder.iterdir()}
    server.blocked = threading.Event()
    server.reloading = threading.Event()
    server.reopen = threading.Event()
    server.finish = threading.Event()


def exercise(folder, server):
    manifest = server.base + "/manifest.json"
    intro = [{"t": 0.2, "open_url": manifest}]
    tree = json.loads(run(folder, "addon-install", intro, 1.25, "1440x900"))
    install = center(tree["accessibility"], "addon-install")
    assert install

    # Use a Core player link so the native app starts directly in the player on both launches.
    connection = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=4)
    try:
        connection.request("GET", "/stream/movie/rune:demo.json")
        source = json.load(connection.getresponse())["streams"][0]
    finally:
        connection.close()

    def player_link(url):
        encoded = base64.b64encode(zlib.compress(json.dumps(dict(source, url=url)).encode()))
        addon = quote(manifest, safe="")
        return f"stremio:///player/{quote(encoded, safe='')}/{addon}/{addon}/movie/rune%3Ademo/rune%3Ademo"

    route = player_link(source["url"])
    store = folder/"XDG_DATA_HOME/stremio-rune"
    profile = store/"profile.json"
    library = store/"library_recent.json"

    def saved():
        return json.loads(library.read_text())["items"]["rune:demo"]["state"]

    with desktop(folder) as (env, dpy):
        def click(point):
            x, y = point
            xtest.fake_input(dpy, X.MotionNotify, x=x, y=y)
            xtest.fake_input(dpy, X.ButtonPress, 1)
            xtest.fake_input(dpy, X.ButtonRelease, 1)
            dpy.sync()

        def control(*args):
            result = subprocess.run(["playerctl", "-p", "stremio_rune", *args],
                                    env=env, capture_output=True, text=True, timeout=4)
            return result.stdout.strip()

        def position():
            return float(control("position") or -1)

        def start():
            wait_for(lambda: control("status") == "Playing" and position() > 0.6)
            control("pause")
            wait_for(lambda: control("status") == "Paused")

        server.hits.clear()
        with app(folder, env, dpy, manifest, quit_by_key=True):
            wait_for(lambda: ("/manifest.json", None) in server.hits)
            time.sleep(0.85)
            click(install)
            wait_for(lambda: profile.is_file() and "org.example.rune" in profile.read_text())

        # Quit directly from the player. Returning to Details would flush progress earlier.
        with app(folder, env, dpy, route, quit_by_key=True) as window:
            # MPRIS reports the requested time before decoding the new frame.
            # Check the center patch of the test clip on the actual X display.
            geometry = window.get_geometry()

            def patch():
                return window.get_image(geometry.width//2, geometry.height//2,
                                        1, 1, X.ZPixmap, 0xFFFFFFFF).data  # BGRX

            start()
            wait_for(lambda: patch()[2] > 210)
            control("position", "10")
            wait_for(lambda: abs(position() - 10) < 0.2)
            wait_for(lambda: patch()[0] > 210 and patch()[2] < 40)
            wait_for(lambda: abs(saved()["timeOffset"] - 10_000) < 200)
        state = saved()
        assert abs(state["timeOffset"] - 10_000) < 200, state

        with app(folder, env, dpy, route, quit_by_key=True):
            start()
            assert 9.8 <= position() <= 14, position()
            control("position", "18")
            wait_for(lambda: abs(position() - 18) < 0.2)
            control("play")
            wait_for(lambda: control("status") == "Playing")
            wait_for(lambda: control("status") == "Stopped")
        state = saved()
        assert state["timeOffset"] == 0 and state["timesWatched"] == 0, state

        # A paused jump across the watched threshold must only move the
        # resume offset, including when the manifest takes time to reopen.
        create_segments(folder/"segments", server)
        before = state["timeWatched"]
        try:
            with app(folder, env, dpy, player_link(server.base+"/slow.mpd"), quit_by_key=True) as window:
                start()
                assert server.blocked.wait(5)
                wait_for(lambda: patch()[2] > 210)
                control("position", "16")
                wait_for(lambda: abs(position()-16) < 0.2)
                keyboard(dpy, "F5")
                assert server.reloading.wait(5)
                time.sleep(2.5)
                keyboard(dpy, "F5")
                server.reopen.set()
                wait_for(lambda: patch()[0] > 210 and patch()[2] < 40)
                assert control("status") == "Paused" and abs(position()-16) < 0.2
        finally:
            server.reopen.set()
            server.finish.set()
        state = saved()
        print("Slow reload. Offset, extra watched ms and count", state["timeOffset"],
              state["timeWatched"]-before, state["timesWatched"])
        assert abs(state["timeOffset"]-16_000) < 200, state
        assert 0 <= state["timeWatched"]-before < 5000 and state["timesWatched"] == 0, state

        # No pause or clean exit can save this session. Wait for a second
        # on-disk position while it plays, then interrupt our child process.
        clip = folder/"longer.mp4"
        create(clip, duration=60)
        server.clip = clip.read_bytes()
        with (folder/"desktop.log").open("ab") as log, subprocess.Popen(
                [APP, route], env=env, cwd=folder, stdout=log, stderr=log) as child:
            try:
                wait_for(lambda: control("status") == "Playing" and position() > 16.1)
                wait_for(lambda: saved()["timeOffset"] > 26_000, 23)
                checkpoint = saved()
                at = position()
                assert control("status") == "Playing"
                assert abs(checkpoint["timeOffset"] / 1000 - at) < 2, (at, checkpoint)
                assert checkpoint["timesWatched"] == 0, checkpoint
            finally:
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=5)
        assert saved() == checkpoint
        with app(folder, env, dpy, route, quit_by_key=True):
            start()
            recovered = position()
            assert abs(checkpoint["timeOffset"] / 1000 - recovered) < 2, (recovered, checkpoint)
            print("Uninterrupted save and restart", checkpoint["timeOffset"] / 1000, recovered)

        scratch = folder/"scratch"
        scratch.mkdir()
        with app(folder, dict(env, TMPDIR=str(scratch)), dpy, "--temporary", quit_by_key=True):
            wait_for(lambda: any(scratch.glob("*/stremio-rune/app.lock")))
        assert not list(scratch.glob("*/stremio-rune")), "Temporary guest store left behind"
        print("Direct quit, resume after restart, end-of-file cleanup and temporary storage passed.")


def main(folder):
    clip = folder/"clip.mp4"
    create(clip)
    with ThreadingHTTPServer(("127.0.0.1", 0), DelayedMovie) as server:
        server.base = f"http://127.0.0.1:{server.server_port}"
        server.clip = clip.read_bytes()
        server.hits = []
        server.media = {}
        server.slow = False
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            exercise(folder, server)
        finally:
            server.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-resume-") as tmp:
        main(Path(tmp))
