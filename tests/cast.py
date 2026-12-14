"""Exercise the Rune player against a loopback Cast receiver, without mDNS.

Pass a built stremio-rune path as the only optional argument. Requires ffmpeg
and openssl. Uses a temporary certificate and a locally generated video.
"""
import json
import socket
import ssl
import struct
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.request import Request, urlopen

from desktop import Addon, key, run, tap
from http.server import ThreadingHTTPServer
import threading


def varint(n):
    return bytes([n]) if n < 128 else bytes([n % 128 + 128]) + varint(n >> 7)


def readvar(stream):
    n = 0
    for shift in range(0, 35, 7):
        b = next(stream)
        n |= (b & 127) << shift
        if b < 128:
            return n
    raise ValueError("Oversize integer")


def string(index, value):
    data = value.encode()
    return varint(index * 8 + 2) + varint(len(data)) + data


def receive(reader):
    length = struct.unpack(">I", reader.read(4))[0]
    buf = iter(reader.read(length))
    fields = {}
    for tag in buf:
        if tag % 8 == 0:
            readvar(buf)
        else:
            assert tag % 8 == 2
            fields[tag >> 3] = bytes(next(buf) for _ in range(readvar(buf))).decode()
    return fields, json.loads(fields[6])


def respond(conn, fields, message):
    payload = (b"\x08\0" + string(2, fields[3]) + string(3, fields[2])
               + string(4, fields[4]) + b"\x28\0" + string(6, json.dumps(message)))
    conn.sendall(struct.pack(">I", len(payload)) + payload)


def receiver(listener, context, clip, queue=False):
    commands = []
    sock, _ = listener.accept()
    with context.wrap_socket(sock, server_side=True) as conn, conn.makefile("rb") as reader:
        conn.settimeout(10)
        app = dict(appId="CC1AD845", displayName="Test receiver", sessionId="one",
                   transportId="video", namespaces=[{"name": "urn:x-cast:com.google.cast.media"}])
        volume = dict(level=0.4, muted=False)
        status = dict(mediaSessionId=7, playerState="PLAYING", currentTime=0)
        while True:
            fields, msg = receive(reader)
            kind = msg["type"]
            if kind == "CONNECT":
                continue
            if kind == "PING":
                respond(conn, fields, {"type": "PONG"})
                continue
            commands.append(kind)
            if kind == "GET_STATUS" or kind == "SET_VOLUME":
                volume.update(msg.get("volume", {}))
                out = dict(type="RECEIVER_STATUS", status=dict(applications=[app], volume=volume))
            else:
                if kind == "LOAD":
                    status = dict(mediaSessionId=7 + commands.count("LOAD"), playerState="PLAYING", currentTime=0)
                    if queue:
                        expected = ["local-sample.mp4", "second.mp4", "local-sample.mp4", "second.mp4"]
                        assert msg["media"]["metadata"]["title"] == expected[commands.count("LOAD") - 1]
                    url = msg["media"]["contentId"]
                    assert url.startswith("http://127.0.0.1:") and clip.name not in url
                    request = Request(url, headers={"Range": "bytes=20-2047"})
                    with urlopen(request, timeout=4) as res:
                        assert res.status == 206
                        assert res.read() == clip.read_bytes()[20:2048]
                    status["media"] = dict(contentId=url, duration=42)
                    status["currentTime"] = msg["currentTime"]
                elif kind == "PAUSE":
                    status["playerState"] = "PAUSED"
                elif kind == "PLAY":
                    status["playerState"] = "PLAYING"
                elif kind == "SEEK":
                    assert msg["currentTime"] >= 10
                    status["currentTime"] = msg["currentTime"]
                    if queue:
                        status.update(playerState="IDLE", currentTime=42, idleReason="FINISHED")
                elif kind == "STOP":
                    status["playerState"] = "IDLE"
                    status["idleReason"] = "CANCELLED"
                else:
                    raise AssertionError(kind)
                out = dict(type="MEDIA_STATUS", status=[status])
            respond(conn, fields, {**out, "requestId": msg["requestId"]})
            if kind == "STOP":
                return commands


def main(folder):
    clip = folder / "local-sample.mp4"
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=10",
                    "-t", "42", "-c:v", "libx264", "-preset", "ultrafast", "-y", clip], check=True)
    cert, private = folder / "test.crt", folder / "test.key"
    subprocess.run(["openssl", "req", "-x509", "-nodes", "-newkey", "rsa:2048", "-days", "1",
                    "-subj", "/CN=localhost", "-keyout", private, "-out", cert],
                   check=True, stderr=subprocess.DEVNULL)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, private)
    with socket.create_server(("127.0.0.1", 0)) as sock, ThreadPoolExecutor(1) as pool:
        sock.settimeout(10)
        result = pool.submit(receiver, sock, context, clip)
        address = f"127.0.0.1:{sock.getsockname()[1]}"
        steps = [{"t": 0.25, "open_files": [str(clip)]}, tap(1.0, "cast"), tap(1.5, "cast-address"),
                 {"type": "type", "t": 1.7, "text": address, "every": 0.01}, tap(2.3, "cast-connect"),
                 tap(2.65, "cast-start"), tap(3.7, "pause"), key(4.25, "Right"), tap(4.85, "mute"),
                 tap(5.6, "cast-stop")]
        tree = run(folder, "cast", steps, 6.7)
        commands = result.result(timeout=10)
        assert commands == ["GET_STATUS", "LOAD", "PAUSE", "SEEK", "SET_VOLUME", "STOP"], commands
        assert "cast-stop" not in tree and "local-sample.mp4" in tree
        assert "00:00:1" in tree and "00:00:42" in tree, "Playback position was lost"
        print("Verified Cast control, byte-range playback and return to libmpv.")
        second = folder / "second.mp4"
        second.hardlink_to(clip)
        result = pool.submit(receiver, sock, context, clip, True)
        queue = [{"t": 0.25, "open_files": [str(clip), str(second)]}] + steps[1:6]
        queue += [tap(3.7, "next"), tap(4.8, "previous"), key(5.9, "Right"), tap(7.2, "cast-stop")]
        tree = run(folder, "cast-queue", queue, 8.1)
        commands = result.result(timeout=10)
        assert commands == ["GET_STATUS", "LOAD", "LOAD", "LOAD", "SEEK", "LOAD", "STOP"], commands
        assert "cast-stop" not in tree and "second.mp4" in tree
        print("Verified manual navigation and autoplay on one Cast connection.")
        with ThreadingHTTPServer(("127.0.0.1", 0), Addon) as server:
            server.base = f"http://127.0.0.1:{server.server_port}"
            server.hits = []
            server.slow = False
            server.picker = True
            server.clip = clip.read_bytes()
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                result = pool.submit(receiver, sock, context, clip)
                show = [{"t": 0.25, "open_url": server.base + "/manifest.json"}, tap(0.95, "addon-install"),
                        {"t": 1.4, "open_url": "stremio:///detail/series/rune%3Ashow/rune%3Ashow%3A1%3A1"},
                        tap(2.3, "stream-0")]
                show += [dict(step, t=step["t"] + 2.2) for step in steps[1:6]]
                show += [tap(5.9, "next"), tap(7.1, "stream-0"), tap(8.5, "cast-stop")]
                tree = run(folder, "cast-picker", show, 9.2)
                commands = result.result(timeout=10)
                assert commands == ["GET_STATUS", "LOAD", "PAUSE", "LOAD", "STOP"], commands
                assert "Second episode" in tree and "cast-stop" not in tree
                print("Verified a single receiver connection across the next episode's stream picker.")
            finally:
                server.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-cast-") as tmp:
        main(Path(tmp))
