"""Exercise close-to-tray in the private Sway session created by wayland.sh."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

import dbus
import dbus.service
import dbus.mainloop.glib
from gi.repository import GLib

from desktop import APP

WATCHER = "org.kde.StatusNotifierWatcher"
ROUTE = "stremio:///settings/device"


class Host(dbus.service.Object):
    item = None

    @dbus.service.method(WATCHER, in_signature="s", out_signature="")
    def RegisterStatusNotifierItem(self, address):
        if str(address).startswith(":"):
            self.item = str(address)

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="ss", out_signature="v")
    def Get(self, interface, prop):
        assert interface == WATCHER and prop == "IsStatusNotifierHostRegistered"
        return dbus.Boolean(True, variant_level=1)

    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        return {"IsStatusNotifierHostRegistered": dbus.Boolean(True, variant_level=1)}


def sway(command):
    subprocess.run(["swaymsg", command], check=True, stdout=subprocess.DEVNULL)


def visible():
    return b"org.stremio.Rune" in subprocess.check_output(["swaymsg", "-t", "get_tree"])


def exercise(root):
    # Have the app create a current guest profile before exercising the close
    # preference. The separate X11 window policy test clicks the actual switch.
    profile = root / "data/stremio-rune/profile.json"
    assert not profile.exists()
    with (root / "initial.log").open("wb") as log, subprocess.Popen(
            [APP, ROUTE], stdout=log, stderr=subprocess.STDOUT) as first:
        try:
            for _ in range(100):
                if visible():
                    break
                assert first.poll() is None
                time.sleep(0.08)
            assert visible()
            sway('[app_id="^org[.]stremio[.]Rune$"] focus')
            time.sleep(1.2)
            # The headless seat gains keyboard capability when wtype connects.
            # Wait until the new keymap and our first preference write arrive.
            for _ in range(3):
                subprocess.run(["wtype", "-s", "450", "-k", "Shift_L", "-s", "250", "-M", "ctrl",
                                "-s", "150", "-k", "minus", "-s", "150", "-m", "ctrl", "-s", "600"], check=True)
                if profile.exists():
                    break
            assert profile.exists(), "No preference write after Ctrl+minus"
            subprocess.run(["grim", "zoom.png"], check=True)
            sway('[app_id="^org[.]stremio[.]Rune$"] kill')
            assert first.wait(timeout=8) == 0
        finally:
            if first.poll() is None:
                first.kill()
    guest = json.loads(profile.read_text())
    assert not guest.get("auth") and guest["settings"]["quitOnClose"]
    assert guest["settings"]["interfaceScale"] == 75, "Ctrl+minus did not zoom out"
    guest["settings"].update(quitOnClose=False, interfaceScale=100)
    profile.write_text(json.dumps(guest))
    dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    host = Host(dbus.service.BusName(WATCHER, bus, do_not_queue=True), "/StatusNotifierWatcher")
    context = GLib.MainContext.default()
    close = '[app_id="^org[.]stremio[.]Rune$"] kill'
    with (root / "app.log").open("wb") as log, subprocess.Popen(
            [APP, ROUTE], stdout=log, stderr=subprocess.STDOUT) as client:

        def wait(predicate, message):
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                assert client.poll() is None, "window closed unexpectedly"
                while context.pending():
                    context.iteration(False)
                if predicate():
                    return
                time.sleep(0.04)
            raise AssertionError(message)

        try:
            wait(visible, "Rune did not map its window")
            wait(lambda: host.item, "No tray item registered after disabling Quit on close")
            time.sleep(0.25)
            sway(close)
            wait(lambda: not visible(), "Window did not hide")
            item = bus.get_object(host.item, "/StatusNotifierItem", introspect=False)
            item.Activate(0, 0, dbus_interface="org.kde.StatusNotifierItem", signature="ii")
            wait(visible, "Clicking the tray icon failed to restore Rune")
            sway(close)
            wait(lambda: not visible(), "Window did not hide again")
            bus.release_name(WATCHER)
            wait(visible, "Losing the tray host left the app inaccessible")
            time.sleep(0.4)
            subprocess.run(["wtype", "-s", "400", "-k", "Shift_L", "-s", "400"], check=True)
            sway(close)
            time.sleep(0.5)
            assert visible(), "Without a host the window must remain accessible"
            subprocess.run(["grim", "confirm.png"], check=True)
            sway('[app_id="^org[.]stremio[.]Rune$"] focus')
            subprocess.run(["wtype", "-s", "450", "-k", "Escape", "-s", "450"], check=True)
            def dismissed():
                subprocess.run(["grim", "cancel.png"], check=True)
                return Path("confirm.png").read_bytes() != Path("cancel.png").read_bytes()

            wait(dismissed, "Escape did not dismiss the close dialog")
            subprocess.run(["wtype", "-s", "450", "-k", "Shift_L", "-s", "250", "-M", "ctrl",
                            "-s", "120", "-k", "q", "-s", "120", "-m", "ctrl"], check=True)
            assert client.wait(timeout=8) == 0
        finally:
            if client.poll() is None:
                client.kill()
    print("Tray activation, host loss, close without tray, Cancel and Quit passed.")


if __name__ == "__main__":
    root = Path(sys.argv[2]).resolve()
    if (root != Path.cwd() or os.getenv("XDG_RUNTIME_DIR") != str(root / "runtime")
            or os.getenv("HOME") != str(root / "home") or os.getenv("WLR_BACKENDS") != "headless"
            or not os.getenv("SWAYSOCK", "").startswith(str(root / "runtime/sway-ipc."))):
        sys.exit("Use tests/check tray to start an isolated session")
    exercise(root)
