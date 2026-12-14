"""Opt-in integration test for the verified Stremio Service distribution.

Requires FFmpeg, a bundled or system Node.js, and an unused port 11470. Run
tools/prepare-runtime first. A private test torrent requires no public peers.
Each run uses Rune's disposable guest storage.
"""
import hashlib
import json
import subprocess
import threading
from contextlib import contextmanager
from http.server import ThreadingHTTPServer
import socket
import tempfile
from pathlib import Path

from desktop import APP, Addon, key, run, tap


def encode(value):
    if isinstance(value, dict):
        return b"d" + b"".join(encode(k) + encode(v) for k, v in sorted(value.items())) + b"e"
    if isinstance(value, list):
        return b"l" + b"".join(encode(v) for v in value) + b"e"
    if isinstance(value, int):
        return b"i%d" % value + b"e"
    if isinstance(value, str):
        value = value.encode()
    return b"%d:" % len(value) + value


def offline():
    with socket.socket() as sock:
        assert sock.connect_ex(("127.0.0.1", 11470)) != 0, "Port 11470 is in use"


@contextmanager
def external_service(exit_after_settings, *, last_video=None, youtube=None):
    """Simulate a separately installed service that can exit while Rune is open."""
    seen = threading.Event()
    served_video = threading.Event()

    class Settings(Addon):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if youtube and self.path.startswith("/yt/"):
                youtube(self)
                return
            if last_video and self.path.split("?")[0] == f"/{last_video[0]}/0":
                self.respond(last_video[1], "video/mp4")
                served_video.set()
                self.server.shutdown()
                self.server.server_close()
                return
            if self.path != "/settings":
                self.send_error(404)
                return
            body = json.dumps({
                "baseUrl": "http://127.0.0.1:11470/",
                "values": {
                    "appPath": "/test", "cacheRoot": "/test", "serverVersion": "4.21.1",
                    "remoteHttps": "", "cacheSize": 0, "btMaxConnections": 55,
                    "btHandshakeTimeout": 10000, "btRequestTimeout": 9000,
                    "btDownloadSpeedSoftLimit": 0, "btDownloadSpeedHardLimit": 0,
                    "btMinPeersForStable": 5,
                },
            }).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            seen.set()
            if exit_after_settings:
                self.server.shutdown()
                self.server.server_close()

    with ThreadingHTTPServer(("127.0.0.1", 11470), Settings) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
        thread.start()
        try:
            yield
            assert seen.is_set()
            if last_video:
                assert served_video.is_set(), "The external service did not serve the original video"
        finally:
            server.shutdown()
            thread.join(timeout=3)


def youtube_playback(folder):
    video = folder / "trailer.mp4"
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=12",
                    "-t", "12", "-c:v", "libx264", "-preset", "ultrafast", "-movflags", "+faststart",
                    str(video)], check=True)
    requests = []

    def resolve(handler):
        requests.append(handler.path)
        if handler.path == "/yt/abcdef12345":
            handler.respond(video.read_bytes(), "video/mp4")
        else:
            handler.send_error(404)

    class WatchLinkAddon(Addon):
        def do_GET(self):
            if self.path.startswith("/stream/"):
                self.send_json({"streams": [{"url": "https://youtu.be/abcdef12345?t=9", "name": "Watch link"}]})
            elif self.path.startswith("/subtitles/"):
                self.send_json({"subtitles": []})
            else:
                super().do_GET()

    with external_service(False, youtube=resolve):
        failure = [{"t": 0.7, "open_url": "https://www.youtube.com/watch?v=aBcD_12-345"}]
        tree = run(folder, "youtube-offline", failure, 3.0, "720x480")
        assert "/yt/aBcD_12-345" in requests
        assert all(key in tree for key in ["player-error", "open-youtube", "retry-media", "leave-media"])
        success = [{"t": 0.7, "open_url": "https://youtu.be/abcdef12345"}]
        tree = run(folder, "youtube-resolved", success, 3.0)
        assert "/yt/abcdef12345" in requests
        assert "open-youtube" not in tree and "player-error" not in tree
        assert "00:00:12" in tree and '"pause"' in tree
        other = [{"t": 0.7, "open_url": "http://127.0.0.1:11470/missing.mp4"}]
        tree = run(folder, "non-youtube-error", other, 2.6)
        assert "player-error" in tree and "open-youtube" not in tree

        # Convert a watch URL only for playback. Core needs the original
        # source to recognize the same stream on the next visit.
        requests.clear()
        with ThreadingHTTPServer(("127.0.0.1", 0), WatchLinkAddon) as addon:
            addon.base = f"http://127.0.0.1:{addon.server_port}"
            addon.hits = []
            thread = threading.Thread(target=addon.serve_forever, daemon=True)
            thread.start()
            try:
                detail = "stremio:///detail/movie/rune%3Ademo"
                steps = [{"t": 0.2, "open_url": addon.base + "/manifest.json"}, tap(1, "addon-install"),
                         {"t": 1.5, "open_url": detail}, tap(2.5, "stream-0"), key(6.8, "Escape"),
                         {"t": 7.25, "open_url": "stremio:///discover"}, {"t": 8.05, "open_url": detail}]
                tree = run(folder, "youtube-last-used", steps, 9.5)
                assert "/yt/abcdef12345" in requests
                assert "Watch link" in tree and "Last used" in tree
            finally:
                addon.shutdown()
                thread.join(timeout=3)


def main(folder):
    assert any((base/"stremio-service/server.js").is_file() for base in
               [APP.parent, APP.parent.parent/"lib/stremio-rune"]), "Run tools/prepare-service first"
    fixture = folder / "fixture.torrent"
    fixture.write_bytes(encode(dict(announce="http://127.0.0.1:1/announce", info={
        "name": "Rune sample", "private": 1, "piece length": 16384,
        "pieces": hashlib.sha1(bytes(200)).digest(),
        "files": [{"length": 100, "path": ["file01.mp4"]}, {"length": 100, "path": ["file02.mp4"]}],
    })))
    offline()
    tree = run(folder, "torrent-on-demand", [{"t": 0.22, "open_files": [str(fixture)]}], 3.6)
    assert all(s in tree for s in ["Rune sample", "file01.mp4", "file02.mp4"])
    offline()
    steps = [tap(0.5, "nav-settings"), tap(0.95, "settings-streaming"), tap(1.5, "local-service")]
    tree = run(folder, "server-options", steps, 4.0)
    assert "Stop service" in tree and "Online" in tree and "Cache size" in tree
    offline()
    tree = run(folder, "torrent", steps + [{"t": 3.6, "open_files": [str(fixture)]}], 6.0)
    assert all(s in tree for s in ["Rune sample", "file01.mp4", "file02.mp4"])
    offline()
    tree = run(folder, "stop", steps + [tap(3.6, "local-service")], 4.6)
    assert "Start service" in tree and "server-offline" in tree
    offline()
    with external_service(False):
        tree = run(folder, "external-ready", steps[:2], 2.0)
        assert "Online" in tree and "local-service" not in tree
    with external_service(True):
        tree = run(folder, "external-exit", steps[:2], 2.2)
        assert "Start service" in tree and "server-offline" in tree
    with external_service(True):
        tree = run(folder, "torrent-after-exit", [{"t": 1.4, "open_files": [str(fixture)]}], 5.0)
        assert all(s in tree for s in ["Rune sample", "file01.mp4", "file02.mp4"])
    offline()
    youtube_playback(folder)
    offline()
    print("Verified service lifecycle, external shutdown recovery, options and torrent selection.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-service-") as tmp:
        main(Path(tmp))
