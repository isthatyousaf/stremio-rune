"""Test native track selection, scrubbing controls and playback settings."""
from pathlib import Path
import re
import subprocess
import tempfile
from desktop import run, key, tap


def check(folder):
    caption = folder/"sample.srt"
    caption.write_text("1\n00:00:00,000 --> 00:00:20,000\nSample caption\n")
    clip = folder/"tracks.mp4"
    subprocess.run([
        "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=480x270:rate=24",
        "-f", "lavfi", "-i", "sine=frequency=440", "-i", caption,
        "-map", "0", "-map", "1", "-map", "1", "-map", "2", "-map", "2", "-map", "2",
        "-t", "42", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-c:s", "mov_text",
        "-metadata:s:a:0", "language=eng", "-metadata:s:a:1", "language=fra",
        "-metadata:s:s:0", "language=eng", "-metadata:s:s:1", "language=spa",
        "-metadata:s:s:2", "language=eng", clip], check=True, timeout=30)
    start = [{"t": 0.3, "open_files": [str(clip)]}, tap(1.4, "pause")]
    info = start + [{**key(1.65, "i"), "shift": True}]
    tree = run(folder, "playback-info", info, 2.2)
    assert "playback-info" in tree and "Software" in tree and "H264" in tree
    tree = run(folder, "close-playback-info", info + [key(2.0, "Escape")], 2.45)
    assert "playback-info" not in tree and "player" in tree
    changes = start + [key(1.7, "s"), tap(2.0, "sub-language-1"), tap(2.25, "sub-delay-add"),
                       tap(2.5, "sub-size-add"), tap(2.75, "sub-position-add")]
    tree = run(folder, "captions", changes, 3.25, "800x540")
    assert "Español" in tree and "sub-language-1-selected" in tree
    assert "+0.1 s" in tree and "125%" in tree and "6%" in tree
    tree = run(folder, "variants", changes + [
        tap(3.1, "sub-language-0"), tap(3.45, "sub-variant-1"),
        tap(3.8, "sub-delay-reset"), tap(4.05, "sub-size-reset"), tap(4.35, "sub-position-reset")], 4.8)
    assert "sub-variant-1-selected" in tree and "sub-variant-0-selected" not in tree
    assert "+0.0 s" in tree and "100%" in tree and "5%" in tree
    clock = start + [tap(1.75, "duration")]
    tree = run(folder, "rate", clock + [key(2, "r"), tap(2.5, "speed-1.5")], 3.2)
    assert "1.5x" in tree and re.search("−00:00:2[6-8]", tree), "Remaining time did not follow rate"
    tree = run(folder, "audio", clock + [tap(2.0, "duration"), key(2.3, "a"), tap(2.6, "audio-2"),
                                         tap(3, "audio-delay-remove")], 3.5)
    assert "Français" in tree and "audio-2-selected" in tree and "audio-1-selected" not in tree
    assert "Ends at" in tree and "-0.1 s" in tree
    for name in ("audio-2", "audio-off"):
        reload_steps = start + [key(1.8, "a"), tap(2.1, name), key(2.45, "Escape"),
                                key(2.8, "F5"), key(4.0, "a")]
        tree = run(folder, f"reload-{name}", reload_steps, 4.7)
        assert f"{name}-selected" in tree and "player-error" not in tree
    tree = run(folder, "volume", start+[key(1.8, "Down")], 2.1)
    assert "volume-indicator" in tree and "95%" in tree
    print("Verified track selection, subtitle and audio adjustments, speed, clock and volume.")
    second = folder/"Next sample.mp4"
    second.hardlink_to(clip)
    sidecar = folder/"tracks.en.srt"
    sidecar.write_bytes(caption.read_bytes())
    files = [{"t": 0.25, "open_files": [str(sidecar), str(clip), str(second)]}]
    first = files + [tap(1.35, "pause")]
    tree = run(folder, "queue-captions", first+[tap(1.7, "subtitles")], 2.3)
    assert "tracks.en.srt" in tree and "sub-variant-0-selected" in tree
    reloaded = first + [key(1.7, "4"), key(2.2, "F5"), tap(3.25, "subtitles")]
    tree = run(folder, "reload-local", reloaded, 3.85)
    assert "tracks.en.srt" in tree and "sub-variant-0-selected" in tree
    assert "00:00:16" in tree and "player-error" not in tree
    drawer = first + [tap(1.8, "queue"), tap(2.3, "queue-item-1"), tap(3.2, "pause")]
    tree = run(folder, "queue-selection", drawer, 3.7)
    assert "Next sample.mp4" in tree and "previous" in tree and "queue-items" not in tree
    tree = run(folder, "queue-previous", drawer + [tap(3.65, "previous"), tap(4.45, "pause")], 5)
    assert "tracks.mp4" in tree and "Next sample.mp4" not in tree
    muted = files + [tap(1.05, "mute")]
    near_end = muted + [key(1.45, "8")]
    tree = run(folder, "queue-watch", near_end + [tap(1.9, "watch-now"), tap(2.9, "pause")], 3.4)
    assert "Next sample.mp4" in tree and "next-video" not in tree and "Unmute" in tree
    tree = run(folder, "queue-dismiss", near_end + [tap(1.9, "dismiss-next"), key(2.4, "End")], 3.6)
    assert "tracks.mp4" in tree and "Next sample.mp4" not in tree and "next-video" not in tree
    tree = run(folder, "queue-next", muted + [key(1.55, "End")], 3.75)
    assert "Next sample.mp4" in tree, "Queue did not advance at end of file"
    assert "Unmute" in tree, "Autoplay failed to preserve mute"
    print("Verified multi-file open, matching sidecar captions, queue navigation and autoplay.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-tracks-") as tmp:
        check(Path(tmp))
