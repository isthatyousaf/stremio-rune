"""Select native UI labels from the Web client's pinned translation checkout."""
import json
import re
import sys
from pathlib import Path

root = Path(__file__).resolve().parents[1]
web, source = map(Path, sys.argv[1:3])
common = web / "src/common"


def read(file):
    return json.loads(file.read_text(encoding="utf-8-sig"))


def write(name, contents):
    (root / "assets" / name).write_text(json.dumps(contents, ensure_ascii=False, indent=1)+"\n")


languages = read(common / "interfaceLanguages.json")
write("languages.json", read(common / "languageNames.json"))
dictionary = read(source / "en-US.json")
labels = {v.casefold(): k for k, v in dictionary.items() if isinstance(v, str)}
aliases = {
    "Who’s watching?": "USER_PROFILES_SWITCH_PROFILE_TITLE", "Guest": "SETTINGS_ACCOUNT_GUEST",
    "Read privacy policy": "PRIVACY_POLICY", "Read terms": "TERMS_OF_SERVICE",
    "Send me news and offers": "MARKETING_AGREE",
    "See All": "SEE_ALL", "Addons": "ADDONS", "Search videos": "SEARCH_VIDEOS",
    "Auto-play next video": "AUTO_PLAY", "Pause when minimized": "SETTINGS_PAUSE_MINIMIZED",
    "Hide spoilers": "SETTINGS_BLUR_UNWATCHED_IMAGE", "UI Language": "SETTINGS_UI_LANGUAGE",
    "Primary subtitles": "SETTINGS_SUBTITLES_LANGUAGE", "Secondary subtitles": "SETTINGS_SECONDARY_SUBTITLES_LANGUAGE",
    "Audio language": "SETTINGS_DEFAULT_AUDIO_TRACK", "Secondary audio": "SETTINGS_SECONDARY_AUDIO_TRACK",
    "Open file…": "OPEN_FILE", "Hardware decoding": "SETTINGS_HWDEC",
    "Show clock": "SETTINGS_PLAYER_SHOW_CLOCK", "Playback speed":"PLAYBACK_SPEED",
    "Search settings":"SETTINGS_SEARCH", "Subtitle size":"SETTINGS_SUBTITLES_SIZE",
    "Text color":"SETTINGS_SUBTITLES_COLOR","Outline color":"SETTINGS_SUBTITLES_COLOR_OUTLINE",
    "Background color":"SETTINGS_SUBTITLES_COLOR_BACKGROUND","Vertical position":"PLAYER_SUBTITLES_VERTICAL_POSITION",
}
native = set()
for file in sorted((root / "src").rglob("*.rs")):
    native.update(re.findall(r'"([A-Za-z][^"{}\\\n]{1,100})"', file.read_text()))
keys = {}
for value in sorted(native):
    key = aliases.get(value)
    if key not in dictionary:
        key = labels.get(value.casefold())
    if key and len(dictionary[key]) < 130:
        keys[value] = key

files = {p.stem.lower(): p for p in source.glob("*.json")}
locales = []
for lang in languages:
    code, iso = lang["codes"]
    code = {"tl-TM": "ta-IN", "bn-Bd": "bn-BD"}.get(code, code)
    data = read(files[code.lower()])
    translations = {}
    if iso != "eng":
        for text, key in keys.items():
            label = data.get(key)
            if isinstance(label, str) and label.strip() and label != text and not any(x in label for x in ["{{", "%s", "<a "]):
                translations[text] = label
    locales.append(dict(name=lang["name"], code=code, iso=iso, labels=translations))
write("interface.json", locales)
print(len(locales), "locales,", len(keys), "native labels")
