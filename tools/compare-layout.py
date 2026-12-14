#!/usr/bin/env python3
"""Compare unscaled full-window PNGs to locally captured Stremio Web references."""

import argparse
import json
import os
from pathlib import Path
import re
import struct
import subprocess

ROOT = Path(__file__).resolve().parents[1]
PAGES = ("addons", "board", "calendar", "detail", "discover", "downloads",
         "episode", "library", "login", "search", "settings", "signup", "account-menu",
         "settings-player", "settings-streaming", "settings-integrations", "settings-device",
         "settings-account", "settings-shortcuts", "settings-help")


def png_size(image):
    with image.open("rb") as fp:
        header = fp.read(24)
    if not header.startswith(b"\x89PNG\r\n\x1a\n"):
        raise ValueError(f"Not a PNG file: {image}")
    return struct.unpack(">II", header[16:24])


def within(diff, threshold):
    # Each planar channel contributes one flag bit per pixel. Count a pixel as
    # changed if any of the three channels exceeds the requested tolerance.
    count = len(diff) // 3
    flags = diff.translate(bytes(value > threshold for value in range(256)))
    mask = 0
    for plane in range(3):
        mask |= int.from_bytes(flags[plane * count:(plane + 1) * count], "little")
    return round(100.0 * (count - mask.bit_count()) / count, 3)


def compare(reference, native):
    width, height = png_size(reference)
    if png_size(native) != (width, height):
        raise ValueError(f"Image sizes differ: {reference} and {native}")
    graph = ("[0:v]format=gbrp,split[a][c];[1:v]format=gbrp,split[b][d];"
             "[a][b]ssim,nullsink;[c][d]blend=all_mode=difference[out]")
    ffmpeg = subprocess.run([
        "ffmpeg", "-nostdin", "-hide_banner", "-threads", "1",
        "-filter_complex_threads", "1", "-i", reference, "-i", native,
        "-filter_complex", graph, "-map", "[out]", "-frames:v", "1",
        "-pix_fmt", "gbrp", "-c:v", "rawvideo", "-f", "rawvideo", "-"
    ], capture_output=True, timeout=30)
    delta = ffmpeg.stdout
    match = re.search(rb"All:([0-9.+-]+)", ffmpeg.stderr)
    if ffmpeg.returncode or not match or len(delta) != width * height * 3:
        raise RuntimeError(ffmpeg.stderr.decode(errors="replace")[-600:])
    return {"mae": round(sum(delta) / len(delta), 4), "ssim": float(match[1]),
            "identical_pct": within(delta, 0), "within_5_pct": within(delta, 5)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path, help="Web screenshots and fixture directory")
    parser.add_argument("--native", type=Path, help="Compare existing captures instead of rendering")
    parser.add_argument("--complete", action="store_true", help="Require all reference views at each size")
    parser.add_argument("--sizes", default="1440x900", help="Comma-separated window sizes")
    parser.add_argument("--output", type=Path, default=ROOT / "target/comparison")
    args = parser.parse_args()
    args.output.mkdir(exist_ok=True, parents=True)
    sizes = args.sizes.split(",")
    if any(not re.fullmatch(r"[1-9]\d{2,3}x[1-9]\d{2,3}", s) for s in sizes):
        parser.error("Use sizes such as 1440x900,1280x720")
    reference = args.reference.resolve()
    if args.native is None:
        if not (reference / "fixture").is_dir():
            parser.error("The Web fixture directory is missing")
        args.native = args.output
        env = dict(os.environ, RUNE_REFERENCE=str(reference), RUNE_SIZES=args.sizes,
                   RUNE_TEST_SNAPSHOTS=str(args.native.resolve()))
        subprocess.run(["cargo", "test", "--locked", "--bin", "stremio-rune", "--", "--ignored",
                        "--exact", "engine::visual::render_reference_pages"],
                       cwd=ROOT, env=env, check=True)
    results = {}
    for size in sizes:
        for page in PAGES:
            label = page + "-" + size
            web = reference / ("web-" + label + ".png")
            if not web.is_file():
                if args.complete:
                    parser.error(f"Missing reference image {web}")
                continue
            result = compare(web, args.native / ("rune-" + label + ".png"))
            results[label] = result
            print(f"{label:26} MAE {result['mae']:7.3f}   SSIM {result['ssim']:.5f}   "
                  f"identical {result['identical_pct']:6.2f}%   within 5 {result['within_5_pct']:6.2f}%")
    if not results:
        parser.error("No matching screenshots")
    (args.output / "metrics.json").write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    main()
