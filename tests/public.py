"""Opt-in Internet checks. Only built-in guest add-ons and a public video are used."""
import json
from pathlib import Path
import tempfile

from desktop import key, run, tap
from settings import accessibility


def check(folder):
    def capture(name, steps, at=8):
        data = json.loads(run(folder, "public-" + name, steps, at))
        return {item["key"]: item.get("name", "")
                for item in accessibility(data["accessibility"]) if item.get("key")}

    def open_url(url):
        return [{"t": 0.25, "open_url": url}]

    board = capture("board", [])
    assert any(name for k, name in board.items() if k.startswith("poster-")), "No Board posters"
    discover = capture("discover", open_url("stremio:///discover"))
    assert "preview-show" in discover, "No Discover results"
    manifest = run(folder, "public-manifest", open_url("https://v3-cinemeta.strem.io/manifest.json"), 9)
    assert "addon-info" in manifest and "Cinemeta" in manifest, "No Cinemeta manifest"
    assert "latest manifest could not be loaded" not in manifest, "Using cached manifest"
    results = capture("search", [
        tap(0.5, "search"),
        {"t": 0.9, "type": "type", "text": "Arrival", "every": 0.05},
        key(1.65, "Enter"),
    ], 10)
    assert any(name == "Arrival" for k, name in results.items() if k.startswith("poster-"))
    series = capture("series", open_url("stremio:///detail/series/tt0903747"))
    assert "Pilot" in series.get("episode-0", "") and "episode-6" in series, "Missing episodes"
    video = capture("video", [
        *open_url("https://media.w3.org/2010/05/sintel/trailer.mp4"),
        {"t": 9.5, "type": "move", "x": 134, "y": 710},
    ], 10)
    assert "player-error" not in video and video.get("duration") == "00:00:52", "Unexpected media"
    assert video.get("elapsed", "") >= "00:00:02" and "pause" in video, "Playback did not advance"
    print("Verified public Board, Discover, Cinemeta manifest, search, episodes and HTTPS playback.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-guest-") as work:
        check(Path(work))
