"""Exercise the built Linux desktop app and libmpv with an isolated guest profile.

Run 'python tests/desktop.py [path/to/stremio-rune]' after a build. The initial
guest Board can use public catalog endpoints. The test title, add-on and media
are provided over loopback, with no accounts or user data.
"""
import json
import re
import struct
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
APP = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/debug/stremio-rune"


class Addon(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        base = self.server.base
        path = unquote(urlsplit(self.path).path)
        self.server.hits.append((path, self.headers.get("X-Rune-Test")))
        preview = dict(id="rune:demo", type="movie", name="Local sample",
                       poster=base + "/art.png", description="A generated video for testing.",
                       behaviorHints={"defaultVideoId": "rune:demo"})
        if path == "/manifest.json":
            self.send_json(dict(id="org.example.rune", version="1.0.0", name="Rune Test",
                                types=["movie", "series"], resources=["catalog", "meta", "stream", "subtitles"],
                                idPrefixes=["rune:"], catalogs=[dict(type="movie", id="test",
                                name="Local samples", extra=[{"name": "search"}])], logo=base+"/art.png"))
        elif path.startswith("/catalog/"):
            self.send_json({"metas": [preview]})
        elif path == "/meta/series/rune:show.json":
            episodes = [dict(id=f"rune:show:{season}:{episode}", season=season, episode=episode,
                             title=title, released="2024-03-01T12:00:00.000Z", thumbnail=base+"/art.png")
                        for season, episode, title in [(1, 1, "First episode"), (1, 2, "Second episode"),
                                                       (2, 1, "Season premiere")]]
            self.send_json({"meta": dict(id="rune:show", type="series", name="Test series",
                                         poster=base+"/art.png", videos=episodes)})
        elif path == "/stream/series/rune:show:1:3.json":
            self.send_json({"streams": []})
        elif path.startswith("/stream/series/rune:show:"):
            episode = path.split("/")[-1][:-5]
            if episode == "rune:show:1:2" and getattr(self.server, "fail_next", 0):
                self.server.fail_next -= 1
                self.send_error(503)
                return
            self.send_json({"streams": [dict(url=base+f"/episode/{episode}.mp4", name="Local series",
                                             behaviorHints={"bingeGroup": episode if getattr(self.server, "picker", False) else "test-series"})]})
        elif path.startswith("/episode/"):
            self.respond(self.server.clip, "video/mp4", getattr(self.server, "lose_rest", False))
        elif path.startswith("/subtitles/series/"):
            self.send_json({"subtitles": []})
        elif path == "/meta/movie/rune:demo.json":
            self.send_json({"meta": preview})
        elif path in ["/stream/movie/rune:demo.json", "/stream/movie/rune:orphan.json"]:
            self.send_json({"streams": [dict(url=base+"/movie.mp4", name="Test source",
                              behaviorHints={"proxyHeaders": {"request": {"X-Rune-Test": "media-only"}}})]})
        elif path.startswith("/subtitles/movie/rune:demo"):
            self.send_json({"subtitles": [dict(id="test-sub",lang="eng",label="Test subtitle",url=base+"/test.srt")]})
        elif path == "/movie.mp4":
            if self.headers.get("X-Rune-Test") != "media-only":
                self.send_error(403)
                return
            # File identity uses two bounded range reads. Fail only the
            # second full media open, which is the explicit reload.
            if self.headers.get("Range") in (None, "bytes=0-") and getattr(self.server, "until_failure", 0):
                self.server.until_failure -= 1
                if not self.server.until_failure:
                    self.send_error(self.server.failure)
                    return
            self.respond(self.server.clip, "video/mp4")
        elif path == "/test.srt":
            if self.server.slow:
                threading.Event().wait(3)
            self.respond(b"1\n00:00:00,000 --> 00:00:40,000\nRune subtitle sample\n", "application/x-subrip")
        elif path == "/art.png":
            self.respond((ROOT/"assets/images/stremio_symbol.png").read_bytes(), "image/png")
        else:
            self.send_error(404)

    def send_json(self, obj):
        self.respond(json.dumps(obj).encode(), "application/json")

    def respond(self, data, content_type, lose_rest=False):
        size = len(data)
        byte_range = self.headers.get("Range")
        start, end = 0, size
        if byte_range:
            lower, upper = byte_range.split("=")[1].split("-")
            start = int(lower)
            if upper:
                end = min(end, int(upper)+1)
            if start >= end:
                self.send_error(416)
                return
            if lose_rest and start >= size//2:
                self.send_error(404)
                return
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {start}-{end-1}/{size}")
        else:
            self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Length", str(end-start))
        self.end_headers()
        try:
            self.wfile.write(data[start:size//2 if lose_rest else end])
            self.close_connection = self.close_connection or lose_rest
        except (BrokenPipeError, ConnectionResetError):
            pass


def tap(t, key):
    return {"t": t, "type": "tap", "key": key}


def key(t, name):
    return {"t": t, "type": "key", "name": name}


def run(folder, name, steps, at, size="1280x800"):
    script = folder / (name + ".json")
    script.write_text(json.dumps(steps))
    tree = folder / (name + ".tree")
    args = [str(APP), "--realtime", "--size", size, "--scale", "1", "--script", str(script),
            "--at", str(at), "--snap", str(folder/(name+".png")), "--tree", str(tree)]
    result = subprocess.run(args, text=True, errors="backslashreplace", capture_output=True, timeout=40)
    if result.returncode != 0:
        raise AssertionError(f"Process exit {result.returncode}\n{result.stderr[-1800:]}")
    assert "panicked" not in result.stderr, result.stderr[-1200:]
    text = tree.read_text()
    print(name, "OK", flush=True)
    return text


def series(folder, server):
    start = [{"t": 0.2, "open_url": server.base + "/manifest.json"}, tap(0.95, "addon-install"),
             {"t": 1.4, "open_url": "https://web.stremio.com/#/metadetails/series/rune%3Ashow/rune%3Ashow%3A1%3A1"},
             tap(2.3, "stream-0")]
    direct = start[:3] + [tap(2.4, "back")]
    tree = run(folder, "direct-episode-back", direct, 3.3, "720x480")
    assert "episode-0" in tree and "episode-1" in tree, "No way back to the episode list"
    partial = start[:2] + [{"t": 1.4, "open_url": "stremio:///detail/series/rune%3Ashow"},
                           tap(2.3, "search-videos"), {"t": 2.55, "type": "type", "text": "omitted", "every": 0.02}]
    compact = partial[:3] + [{"t": 2.25, "type": "wheel", "x": 355, "y": 240, "dy": -800},
                            tap(2.65, "episode-1"), {"t": 3.4, "type": "wheel", "x": 340, "y": 180, "dy": -800},
                            tap(3.75, "stream-0"), tap(4.85, "pause")]
    tree = run(folder, "compact-episode", compact, 5.3, "720x480")
    assert "Second episode" in tree and "00:00:42" in tree and "player-error" not in tree
    assert ("/episode/rune:show:1:2.mp4", None) in server.hits
    tree = run(folder, "partial-season", partial, 3.2)
    assert "No videos found" in tree and "episode-search" in tree and "lookup-episode" in tree
    tree = run(folder, "partial-lookup", partial + [tap(3.0, "pick-episode-more"), tap(3.35, "lookup-episode")], 4.3)
    assert "Local series" in tree and "Second episode" in tree
    correction = start[:2] + [{"t": 1.4, "open_url": "stremio:///detail/series/rune%3Ashow/rune%3Ashow%3A1%3A3"},
                              tap(2.3, "pick-episode-less"), tap(2.75, "lookup-episode")]
    tree = run(folder, "missing-episode-back", correction[:3] + [tap(2.4, "back")], 3.3, "720x480")
    assert "episode-0" in tree and "episode-1" in tree, "No way back from an unlisted episode"
    tree = run(folder, "manual-episode", correction, 3.6)
    assert "Local series" in tree and "Second episode" in tree, "Manual episode lookup failed"
    assert ("/stream/series/rune:show:1:2.json", None) in server.hits
    # Continue Watching only knows the show. The player still names the episode.
    resumed = start + [tap(3.6, "exit-player"), {"t": 4.2, "open_url": "stremio:///board"},
                       tap(5.4, "resume-0"), {**key(6.6, "i"), "shift": True}, key(8.4, "k")]
    tree = run(folder, "episode-title", resumed, 9)
    assert "S1E1 · First episode" in tree, "No episode name in the player"
    assert "Download speed" in tree and re.search(r'"[0-9.]+[KMG]?B/s"', tree), "No download speed"
    drawer = start + [tap(3.1, "pause"), key(3.5, "i")]
    tree = run(folder, "episode-drawer", drawer, 4.4)
    assert "episode-drawer" in tree and "Second episode" in tree, "No season in sidebar"
    tree = run(folder, "select-season", drawer + [tap(4.1, "Next season")], 4.9)
    assert "Season premiere" in tree and "Season 2" in tree, "Season selection failed"
    tree = run(folder, "select-episode", drawer + [tap(4.1, "episode-1")], 5.2)
    assert "S1E2 · Second episode" in tree and "Local series" in tree, "Wrong episode streams"
    assert "toggle-library" in tree and "toggle-watched" in tree, "No series controls in episode details"
    tree = run(folder, "next-episode", start + [tap(3.5, "next")], 5.2)
    assert ("/episode/rune:show:1:2.mp4", None) in server.hits, "No following stream loaded"
    assert "Second episode" in tree, "Missing next episode title"
    server.picker = True
    picker = start + [tap(3.3, "mute"), tap(3.8, "next"), tap(4.8, "stream-0")]
    tree = run(folder, "next-picker", picker, 6.0)
    assert "Second episode" in tree and "Unmute" in tree, "Mute was lost in the stream picker"
    for name, failures, action in [("reload-picker", 0, key(4.7, "F5")),
                                   ("retry-picker", 2, tap(4.7, "retry-streams"))]:
        # The player fetches the next streams before opening the picker.
        server.fail_next = failures
        tree = run(folder, name, picker[:-1] + [action, tap(5.6, "stream-0")], 6.8)
        assert server.fail_next == 0 and "Second episode" in tree and "Unmute" in tree, name
    server.picker = False
    # The server loses the second half of episode 1. That is not its end.
    server.hits.clear()
    server.lose_rest = True
    lost = start + [key(3.4, "8")]
    tree = run(folder, "lost-connection", lost, 6.5)
    assert ("/episode/rune:show:1:2.mp4", None) not in server.hits, "A failed episode started the next one"
    assert "player-error" in tree and "HTTP 404" in tree, "No error for the lost connection"
    server.lose_rest = False
    server.hits.clear()
    run(folder, "autoplay", start + [key(3.4, "End")], 6.5)
    assert ("/episode/rune:show:1:2.mp4", None) in server.hits, "Autoplay did not start episode 2"


def main(folder):
    clip = folder/"clip.mp4"
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=480x270:rate=12",
                    "-f", "lavfi", "-i", "sine=frequency=440", "-t", "42", "-c:v", "libx264",
                    "-preset", "ultrafast", "-movflags", "+faststart", "-c:a", "aac",
                    "-metadata:s:a:0", "language=eng", "-y", str(clip)], check=True, timeout=25)
    with ThreadingHTTPServer(("127.0.0.1", 0), Addon) as server:
        server.base = f"http://127.0.0.1:{server.server_port}"
        server.hits = []
        server.slow = False
        server.clip = clip.read_bytes()
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            flow = [{"t": 0.2, "open_url": server.base+"/manifest.json"}, tap(0.95, "addon-install"),
                    {"t": 1.45, "open_url": "stremio:///detail/movie/rune%3Ademo"},
                    tap(2.1, "toggle-library"), tap(2.45, "stream-0"),
                    tap(3.45, "pause"), key(3.75, "Right"), key(4.05, "Right"), key(4.35, "Left")]
            orphan = flow[:2] + [{"t": 1.45, "open_url": "stremio:///detail/movie/rune%3Aorphan/rune%3Aorphan"}]
            tree = run(folder, "metadata-failed", orphan, 2.6)
            assert "No metadata found" in tree and "stream-0" in tree and "Test source" in tree
            assert "stream-addon" not in tree, "A single provider should not get a filter"
            tree = run(folder, "metadata-independent-play", orphan + [tap(2.4, "stream-0"), tap(3.6, "pause")], 4.2)
            assert "00:00:42" in tree and "player-error" not in tree
            tvdb = flow[:2] + [{"t": 1.4, "open_url": "https://thetvdb.com/series/breaking-bad"}]
            tree = run(folder, "tvdb-search", tvdb, 2.5)
            assert "breaking bad" in tree and "player-error" not in tree
            assert any("search=breaking bad" in path for path, _ in server.hits)
            tvdb_id = flow[:2] + [{"t": 1.4, "open_url": "https://thetvdb.com/?tab=series&id=81189&lang=eng"}]
            tree = run(folder, "tvdb-id", tvdb_id, 2.5)
            assert "81189" in tree and "thetvdb.com" not in tree
            assert any("search=81189" in path for path, _ in server.hits)
            server.hits.clear()
            tree = run(folder, "subtitle-menu", flow+[tap(4.8, "subtitles")], 5.4)
            assert "Test subtitle" in tree and "sub-variant-0-selected" in tree, "Preferred subtitle not selected"
            assert ("/test.srt", None) in server.hits, "Did not automatically fetch the preferred track"
            assert re.search(r"00:00:1[0-3]", tree) and "00:00:42" in tree, "Wrong paused position after seeking"
            samples = server.clip[:65536] + server.clip[-65536:]
            expected = (len(server.clip) + sum(word for word, in struct.iter_unpack("<Q", samples))) % 2**64
            assert any(path.startswith("/subtitles/movie/rune:demo/") and f"videoHash={expected:016x}" in path
                       and "filename=movie.mp4" in path and f"videoSize={len(server.clip)}" in path
                       for path, _ in server.hits), "Subtitle request omitted the file identity"
            server.hits.clear()
            reload_stream = flow + [tap(4.6, "mute"), key(4.9, "F5"), tap(6.2, "subtitles")]
            tree = run(folder, "reload-stream", reload_stream, 6.9)
            assert re.search(r"00:00:1[0-2]", tree) and "Unmute" in tree and "player-error" not in tree
            assert "Test subtitle" in tree and "sub-variant-0-selected" in tree
            assert server.hits.count(("/test.srt", None)) == 1, "Selected subtitle was downloaded again"
            assert server.hits.count(("/movie.mp4", "media-only")) >= 4, "Video did not reopen"
            # The player repeats a temporary failure without showing it.
            server.until_failure, server.failure = 1, 503
            server.hits.clear()
            tree = run(folder, "temporary-failure", flow, 5.4)
            assert not server.until_failure and "player-error" not in tree and "00:00:42" in tree
            server.until_failure, server.failure = 2, 404
            server.hits.clear()
            retry = reload_stream[:-1] + [tap(6.2, "retry-media"), tap(7.6, "subtitles")]
            tree = run(folder, "retry-reload", retry, 8.4)
            assert not server.until_failure and "player-error" not in tree
            assert re.search(r"00:00:1[0-2]", tree) and "Unmute" in tree
            assert "sub-variant-0-selected" in tree and server.hits.count(("/test.srt", None)) == 1
            captioned = flow + [tap(4.8, "subtitles"), tap(5.0, "sub-variant-0")]
            tree = run(folder, "resume", captioned+[key(5.4, "Escape"), tap(5.8, "exit-player")], 6.6)
            assert ("/test.srt", None) in server.hits, "External subtitle was not requested independently"
            assert "Local sample" in tree and "resume-title" in tree, "Lost resume progress"
            assert "Remove from library" in tree, "Title was not saved"
            reopened = flow + [tap(4.8, "exit-player"), tap(5.25, "resume-title"), tap(6.25, "pause")]
            tree = run(folder, "reopen", reopened, 6.8)
            assert re.search(r"00:00:1[0-4]", tree) and "00:00:42" in tree, "Resume opened at the wrong time"
            assert ("/movie.mp4", "media-only") in server.hits
            assert all(not header for path,header in server.hits if path!="/movie.mp4")
            series(folder,server)
            server.slow = True
            dismissed = flow[:5] + [tap(3.3, "subtitles"), tap(3.7, "sub-off"), key(4.05, "Escape"),
                                    tap(5.8, "pause"), tap(6.25, "subtitles")]
            tree = run(folder, "delayed-subtitle", dismissed, 6.8)
            assert "sub-off-selected" in tree and "sub-variant-0-selected" not in tree, "Late subtitle ignored Off"
            print("Verified stream headers, playback, subtitles, cancellation, seek, library and resume.")
        except Exception:
            print("Loopback requests", server.hits[-40:])
            raise
        finally:
            server.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-guest-") as tmp:
        main(Path(tmp))
