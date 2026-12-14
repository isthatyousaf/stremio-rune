"""Smoke test a normal Linux Rune window using an isolated X server and home.

Run via python tests/linux_window.py [path/to/binary].
Requires Xvfb, python-xlib, dbus-daemon and FFmpeg. No access to an existing desktop display,
account or profile is needed. Only publicly available guest catalogs are used.
"""
import json
import os
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

import window_clip
from Xlib import X, XK, display, protocol
from Xlib.ext import xtest

APP = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/stremio-rune").resolve()


def wait_for(check, seconds=9):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.08)
    raise AssertionError(f"Timed out waiting for {check.__name__}")


def keyboard(dpy, *keys):
    codes = [dpy.keysym_to_keycode(XK.string_to_keysym(k)) for k in keys]
    for k in codes:
        xtest.fake_input(dpy, X.KeyPress, k)
    for k in reversed(codes):
        xtest.fake_input(dpy, X.KeyRelease, k)
    dpy.sync()


def capture(window, file):
    geometry = window.get_geometry()
    w, h = geometry.width, geometry.height
    image = window.get_image(0, 0, w, h, X.ZPixmap, 0xFFFFFFFF).data
    assert len(set(image)) > 32, "Empty frame"
    subprocess.run(["ffmpeg", "-v", "error", "-f", "rawvideo", "-pix_fmt", "bgr0", "-video_size",
                    f"{w}x{h}", "-i", "-", "-frames:v", "1", "-y", file],
                   input=image, check=True, timeout=10)
    return image


@contextmanager
def desktop(folder):
    read, write = os.pipe()
    with subprocess.Popen(["Xvfb", "-displayfd", str(write), "-screen", "0", "1440x900x24",
                           "-nolisten", "tcp", "-noreset"], pass_fds=[write],
                          stdout=subprocess.DEVNULL, stderr=(folder/"x.log").open("wb")) as server:
        os.close(write)
        try:
            with os.fdopen(read) as reader:
                number = int(reader.readline())
            name = f":{number}"
            environment = os.environ.copy()
            for key in ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "XAUTHORITY", "EXTRA_XDG_DATA_DIRS", "RUNE_HEADLESS"]:
                environment.pop(key, None)
            for var in ["HOME", "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME",
                        "XDG_STATE_HOME"]:
                path = folder / var
                path.mkdir(mode=0o700, exist_ok=True)
                environment[var] = str(path)
            environment.update(DISPLAY=name, XDG_SESSION_TYPE="x11", WINIT_UNIX_BACKEND="x11")
            for key in ["AT_SPI_BUS_ADDRESS", "HYPRLAND_INSTANCE_SIGNATURE", "SWAYSOCK", "I3SOCK",
                        "GNOME_KEYRING_CONTROL", "DBUS_STARTER_ADDRESS"]:
                environment.pop(key, None)
            address = f"unix:path={folder}/bus"
            environment.update(DBUS_SESSION_BUS_ADDRESS=address, XDG_CURRENT_DESKTOP="X11",
                           GIO_USE_VFS="local", GSETTINGS_BACKEND="memory")
            with subprocess.Popen(["dbus-daemon", "--session", "--nofork", "--address=" + address],
                                  env=environment, stdout=subprocess.DEVNULL,
                                  stderr=(folder/"bus.log").open("wb")) as bus:
                try:
                    wait_for(lambda: (folder/"bus").is_socket())
                    client = display.Display(name)
                    try:
                        yield environment, client
                    finally:
                        client.close()
                finally:
                    bus.terminate()
        finally:
            server.terminate()


def close_window(window, dpy):
    window.send_event(protocol.event.ClientMessage(
        window=window, client_type=dpy.intern_atom("WM_PROTOCOLS"),
        data=(32, [dpy.intern_atom("WM_DELETE_WINDOW"), X.CurrentTime, 0, 0, 0])))
    dpy.sync()


@contextmanager
def app(folder, environment, dpy, *args, quit_by_key=False):
    log = folder/"desktop.log"
    with log.open("ab") as output, subprocess.Popen([APP, *args], env=environment, cwd=folder,
                                                   stdout=output, stderr=output) as process:
        def mapped_window():
            assert process.poll() is None, log.read_text()[-1500:]
            for window in dpy.screen().root.query_tree().children:
                if window.get_attributes().map_state == X.IsViewable and window.get_geometry().width >= 720:
                    return window
            return None
        try:
            window = wait_for(mapped_window)
            window.set_input_focus(X.RevertToParent, X.CurrentTime)
            dpy.sync()
            yield window
            if quit_by_key:
                keyboard(dpy, "Control_L", "q")
            else:
                close_window(window, dpy)
            assert process.wait(timeout=10) == 0, log.read_text()[-1500:]
        finally:
            if process.poll() is None:
                process.terminate()


def main(folder):
    clip = folder/"test sample.mp4"
    window_clip.create(clip)
    with desktop(folder) as (env, dpy):
        store = folder/"XDG_DATA_HOME/stremio-rune"
        history = store/"search_history.json"
        with app(folder, env, dpy) as window:
            time.sleep(2.3)
            first = capture(window, folder/"board.png")
            keyboard(dpy, "Control_L", "f")
            time.sleep(0.25)
            for letter in "sherlock":
                keyboard(dpy, letter)
            time.sleep(0.75)
            keyboard(dpy, "Return")
            time.sleep(2.3)
            assert first != capture(window, folder/"results.png")
            wait_for(history.is_file)
            assert "sherlock" in json.loads(history.read_text())["items"]
            subprocess.run([APP, clip.name], env=env, cwd=folder, check=True, timeout=7)
            time.sleep(1.4)
            keyboard(dpy, "space")
            time.sleep(0.4)
            capture(window, folder/"pause.png")
            time.sleep(0.4)
            capture(window, folder/"later.png")
            keyboard(dpy, "Right")
            time.sleep(0.65)
            capture(window, folder/"seek.png")
            window_clip.verify(folder)
            keyboard(dpy, "Escape")
            time.sleep(0.4)
        assert history.stat().st_mode & 0o077 == 0
        with app(folder, env, dpy, clip.name) as window:
            time.sleep(1.3)
            capture(window, folder/"open.png")
            keyboard(dpy, "Escape")
            time.sleep(0.45)
            keyboard(dpy, "Control_L", "f")
            time.sleep(0.8)
            capture(window, folder/"restored.png")
        assert "sherlock" in json.loads(history.read_text())["items"]
        assert "panicked" not in (folder/"desktop.log").read_text()
        print("Linux launch, keyboard input, single instance, playback, close and relaunch passed.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-native-") as temp:
        main(Path(temp))
