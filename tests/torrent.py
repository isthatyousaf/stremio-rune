"""End-to-end add-on torrent playback with a private, local seed and tracker.

Run in a loopback-only network namespace. Uses system Python with libtorrent
bindings to serve the generated video. No user accounts or public trackers.
"""
import hashlib
import json
import os
import sys
from http.server import ThreadingHTTPServer
from pathlib import Path
import socket
import struct
import subprocess
import tempfile
import threading
from urllib.parse import unquote, urlsplit

import libtorrent as lt

from desktop import Addon, key, run, tap
from service import encode, external_service, offline


class TorrentAddon(Addon):
    def do_GET(self):
        path = unquote(urlsplit(self.path).path)
        if path == "/announce":
            self.server.announced.set()
            seed = socket.inet_aton("127.0.0.1") + struct.pack(">H", self.server.port)
            self.respond(encode(dict(interval=30, peers=seed)), "application/octet-stream")
        elif path == "/stream/movie/rune:demo.json":
            self.send_json({"streams": [dict(infoHash=self.server.ih, fileIdx=0,
                                             sources=["tracker:" + self.server.base + "/announce"],
                                             name="Local torrent")]})
        else:
            super().do_GET()


def main(folder):
    # The streaming service may try its own public defaults. Prevent egress by
    # requiring an isolated network even if this script is run on its own.
    assert socket.if_nameindex() == [(1, "lo")], "Use a loopback-only network namespace"
    offline()
    clip = folder / "source.mp4"
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=12",
                    "-t", "30", "-c:v", "libx264", "-preset", "ultrafast", "-movflags", "+faststart",
                    str(clip)], check=True, timeout=25)
    data = clip.read_bytes()
    size = 16384
    pieces = b"".join(hashlib.sha1(data[i:i+size]).digest() for i in range(0, len(data), size))
    # libtorrent disables metadata exchange if the private flag is set.
    # Isolation comes from the namespace and the loopback-only tracker.
    info = {"name": clip.name, "piece length": size, "pieces": pieces, "length": len(data)}
    session = lt.session({"listen_interfaces": "127.0.0.1:0", "enable_upnp": False,
                          "enable_natpmp": False, "enable_lsd": False, "enable_dht": False})
    params = lt.add_torrent_params()
    params.ti = lt.torrent_info(encode({"info": info}))
    params.save_path = str(folder)
    params.flags = lt.torrent_flags.seed_mode
    seed = session.add_torrent(params)
    with ThreadingHTTPServer(("127.0.0.1", 0), TorrentAddon) as server:
        server.base = f"http://127.0.0.1:{server.server_port}"
        server.hits = []
        server.slow = False
        server.announced = threading.Event()
        server.port = session.listen_port()
        assert server.port > 0
        server.ih = hashlib.sha1(encode(info)).hexdigest()
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            if "--download-test" in sys.argv:
                seed_data = json.dumps([server.ih, server.server_port, str(clip)])
                subprocess.run(
                    ["cargo", "test", "--locked", "--offline", "--bin", "stremio-rune",
                     "download_through_the_packaged_stremio_service", "--", "--ignored"],
                    env=dict(os.environ, RUNE_TEST_LOCAL_SEED=seed_data), check=True, timeout=180,
                )
                assert server.announced.is_set(), "Download did not contact the tracker"
                assert seed.status().total_payload_upload > 0, "No download bytes sent"
                server.announced.clear()
                offline()
                print("Verified download before playback with a cold service and a private torrent.")
            steps = [{"t": 0.2, "open_url": server.base+"/manifest.json"}, tap(0.95, "addon-install"),
                     {"t": 1.45, "open_url": "stremio:///detail/movie/rune%3Ademo"},
                     {"t": 2.2, "type": "wheel", "x": 330, "y": 230, "dy": -800},
                     tap(2.7, "stream-0")]
            info = {**key(6.85, "i"), "shift": True}
            stats = key(6.25, "d")
            tree = run(folder, "torrent-playback", steps + [stats, info, key(7.4, "Right")], 8.0, "720x480")
            assert server.announced.is_set(), "Service did not contact the local tracker"
            assert seed.status().total_payload_upload > 0, "Service received no video data"
            assert "00:00:30" in tree and "player-error" not in tree and "seek" in tree
            assert "playback-info" in tree and "network-info" not in tree, "Statistics cover player information"
            reverse = steps + [{**info, "t": 6.25}, key(6.85, "d")]
            tree = run(folder, "torrent-statistics", reverse, 7.6, "720x480")
            assert "network-info" in tree and "playback-info" not in tree, "Player information covers statistics"
            offline()
            server.announced.clear()
            # First serve the file from a separate local service, then let that
            # service exit. A user reload must start the bundled replacement.
            with external_service(False, last_video=(server.ih, data)):
                reload_steps = steps + [tap(4.8, "pause"), key(5.3, "5"), key(6.1, "F5")]
                tree = run(folder, "torrent-reload", reload_steps, 10.8, "720x480")
            assert "player-error" not in tree and "00:00:15" in tree and "00:00:30" in tree
            assert server.announced.is_set(), "Reload did not restart the streaming service"
            offline()
        finally:
            server.shutdown()
    session.pause()
    offline()
    print("Verified add-on infoHash, on-demand service, private loopback peer and native video.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-seed-") as tmp:
        main(Path(tmp))
