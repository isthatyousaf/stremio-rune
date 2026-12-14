"""Exercise a local HLS playlist and an HTTP broadcast with no declared length."""
from datetime import datetime, timedelta, timezone
from http.server import ThreadingHTTPServer
from pathlib import Path
import subprocess
import tempfile
import threading
from urllib.parse import unquote, urlsplit
from desktop import Addon, key, run, tap


class Channel(Addon):
    def do_GET(self):
        base = self.server.base
        path = unquote(urlsplit(self.path).path)
        self.server.hits.append(path)
        if path == "/manifest.json":
            self.send_json(dict(id="org.example.live", version="1.0.0", name="Sample broadcasts",
                                types=["tv"], resources=["meta", "stream"], idPrefixes=["rune:"], catalogs=[]))
        elif path == "/meta/tv/rune:channel.json":
            def date(seconds):
                when = self.server.now + timedelta(seconds=seconds)
                return when.isoformat().replace("+00:00", "Z")

            self.send_json({"meta": dict(id="rune:channel", type="tv", name="Test Channel",
                            behaviorHints=dict(defaultVideoId="rune:channel", isLive=True),
                            videos=[dict(id="program:1", title="Morning show", startTime=date(-1800),
                                         endTime=date(30)),
                                    dict(id="program:2", title="Evening show", startTime=date(30),
                                         endTime=date(1800))])})
        elif path == "/stream/tv/rune:channel.json":
            self.send_json({"streams": [dict(name="Test channel", url=base+self.server.path)]})
        elif path == "/continuous.ts":
            self.send_response(200)
            self.send_header("Content-Type", "video/mp2t")
            self.end_headers()
            # One HTTP response. No Content-Length, duration, seeking or end marker.
            try:
                for n in range(14):
                    self.wfile.write(self.server.media[f"/test{n}.ts"])
                    self.wfile.flush()
                    threading.Event().wait(0.15)
                threading.Event().wait(5)
            except (ConnectionResetError, BrokenPipeError):
                pass
        elif path in self.server.media:
            self.respond(self.server.media[path], "video/mp2t" if path.endswith(".ts") else "application/vnd.apple.mpegurl")
        else:
            self.send_error(404)


def check(folder):
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=12",
                    "-t", "14", "-c:v", "libx264", "-preset", "ultrafast", "-g", "12", "-f", "hls",
                    "-hls_time", "1", "-hls_list_size", "0", "-hls_flags", "omit_endlist+independent_segments",
                    folder/"test.m3u8"], check=True, timeout=20)
    with ThreadingHTTPServer(("127.0.0.1", 0), Channel) as server:
        server.base = f"http://127.0.0.1:{server.server_port}"
        server.path = "/test.m3u8"
        server.hits = []
        server.media = {"/"+p.name: p.read_bytes() for p in folder.iterdir() if p.suffix in (".m3u8", ".ts")}
        server.now = datetime.now(timezone.utc)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            start = [{"t": 0.25, "open_url": server.base+"/manifest.json"}, tap(0.95, "addon-install"),
                     {"t": 1.4, "open_url": "stremio:///detail/tv/rune%3Achannel/rune%3Achannel"},
                     tap(2.3, "stream-0")]
            tree = run(folder, "live-guide", start+[key(4, "i")], 4.5)
            assert "LIVE" in tree and "Morning show" in tree and "Evening show" in tree, server.hits
            assert any(path.endswith(".ts") for path in server.hits), server.hits
            tree = run(folder, "live-recent", start+[tap(4.75, "exit-player"), key(5.15, "1")], 6.5)
            assert "live-resume-0" in tree and "Test Channel" in tree, server.hits
            server.path = "/continuous.ts"
            server.now = datetime.now(timezone.utc)
            tree = run(folder, "continuous-broadcast", start, 4.3)
            assert "/continuous.ts" in server.hits and "LIVE" in tree
            assert "next-video" in tree and "Evening show" in tree and "watch-now" not in tree
            tree = run(folder, "live-history", start+[tap(4.8, "exit-player"), key(5.2, "1")], 6.5)
            assert "live-resume-0" in tree and "Test Channel" in tree, server.hits
            print("Verified live playback, current and next program, and recent channel on Board.")
        finally:
            server.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-broadcast-") as tmp:
        check(Path(tmp))
