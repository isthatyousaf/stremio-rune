"""Generate a moving test card and check the actual pixels in desktop screenshots."""
from pathlib import Path
import subprocess
import sys


def create(path, duration=20):
    # A ten-second seek changes the middle patch from red to blue.
    video = ("testsrc2=size=480x270:rate=12,"
             "drawbox=200:100:80:70:color=red:t=fill,"
             "drawbox=200:100:80:70:color=blue:t=fill:enable='gte(t,10)'")
    subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", video,
                    "-t", str(duration), "-c:v", "libx264", "-preset", "ultrafast", "-y", path],
                   timeout=15, check=True)


def frame(path):
    # Exclude player controls and clock.
    return subprocess.check_output([
        "ffmpeg", "-v", "error", "-i", path,
        "-vf", "crop=iw*0.8:ih*0.6,scale=200:120", "-frames:v", "1", "-pix_fmt", "rgb24",
        "-f", "rawvideo", "-"
    ], timeout=10)


def verify(folder):
    paused, later, seek = [frame(folder / f"{name}.png") for name in ("pause", "later", "seek")]
    pixel = (60*200+100)*3
    assert paused[pixel] > 210 and paused[pixel+2] < 40, "The clip did not open"
    assert paused == later, "Space did not pause the video"
    assert seek[pixel+2] > 210 and seek[pixel] < 40, "Right did not seek forward ten seconds"


if __name__ == "__main__":
    if sys.argv[1] == "create":
        create(Path(sys.argv[2]))
    else:
        verify(Path(sys.argv[2]))
