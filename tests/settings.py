"""Check the desktop and compact settings pages at normal and high zoom."""
import json
from pathlib import Path
import tempfile
from desktop import run, tap, key


def accessibility(node):
    yield node
    for child in node.get("children", []):
        yield from accessibility(child)


def check(folder):
    start = [tap(0.25, "nav-settings")]
    select = start + [tap(0.65, "interface-language"), tap(1.1, "option-7"), tap(1.6, "zoom-175")]
    tree = json.loads(run(folder, "settings-zoom", select, 2.35, "1160x720"))
    elements = list(accessibility(tree["accessibility"]))
    label = next(x for x in elements if x.get("name") == "Oberflächenzoom")
    keys = ["zoom-75", "zoom-100", "zoom-125", "zoom-150", "zoom-175"]
    boxes = [label["bounds"]] + [next(x["bounds"] for x in elements if x.get("key") == k) for k in keys]
    right = 0
    for x, y, width, height in boxes:
        # The tree rounds x and width independently to tenths of a pixel.
        assert round(x - right, 1) >= -0.1 and width > 0 and y >= 0 and y + height <= 720, boxes
        right = x + width
    assert right <= 1160, boxes
    compact = start + [tap(0.6, "settings-player"), tap(1.05, "settings-back"),
                       tap(1.6, "settings-interface"), key(2.2, "Escape")]
    tree = run(folder, "settings-back", compact, 2.65, "910x660")
    assert "settings-hub" in tree and "settings-player" in tree and "settings-menu" not in tree
    direct = [{"t": 0.25, "open_url": "stremio:///settings/streaming"}]
    tree = run(folder, "settings-link", direct, 1.0, "900x620")
    assert "settings-pane-Streaming" in tree and "settings-back" in tree
    hardware = [{"t": 0.2, "open_url": "stremio:///settings/device"}, tap(0.5, "gpu-video")]
    settings = json.loads(run(folder, "settings-tone-map", hardware, 1.15, "1320x900"))
    nodes = {x.get("key"): x for x in accessibility(settings["accessibility"])}
    assert all("checked" in nodes[key]["states"] for key in ("gpu-video", "hwdec"))
    renderer = hardware[:1] + [tap(0.55, "video-renderer")]
    outputs = run(folder, "choose-video-renderer", renderer, 1.2, "1320x1080")
    for label in ["Automatic (GPU)", "GPU with SDR tone mapping", "GPU with frame copy", "Software"]:
        assert label in outputs
    selected = run(folder, "video-renderer", renderer + [tap(1.05, "option-2")], 1.54, "1320x1080")
    assert "GPU with frame copy" in selected and "Automatic (GPU)" not in selected
    # Headless sessions never reach Discord. Verify both consent and revocation.
    device = [{"t": 0.2, "open_url": "stremio:///settings/device"}, tap(0.5, "discord")]
    configured = device + [tap(0.85, "discord-id"), {"t": 1.05, "type": "type", "text": "123456789012345678", "every": 0.01},
                           tap(1.6, "enable-discord")]
    for name, steps, enabled in [("consent", configured, True), ("revoke", configured + [tap(2.0, "discord")], False)]:
        tree = json.loads(run(folder, "settings-" + name, steps, 2.45, "1320x1080"))
        nodes = list(accessibility(tree["accessibility"]))
        assert any(item.get("key") == "select-mpv" for item in nodes)
        assert not any(item.get("key") == "discord-id" for item in nodes)
        switch = next(item for item in nodes if item.get("key") == "discord")
        assert ("checked" in switch["states"]) is enabled, switch
    print("Verified zoom, compact settings, deep links, native device options and opt-in.")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="rune-settings-") as tmp:
        check(Path(tmp))
