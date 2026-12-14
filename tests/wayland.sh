#!/usr/bin/env bash
# Exercise a regular client window in a private headless Wayland compositor.
# Requires Sway, wtype, grim, FFmpeg and dbus-run-session.
set -euo pipefail
if [[ ${1:-} != --isolated ]]; then
    app=$(realpath "${1:-target/debug/stremio-rune}")
    root=$(mktemp -d)
    trap 'rm -rf -- "$root"' EXIT
    mkdir -m700 -p "$root"/{runtime,home,config,state,cache,data}
    env -u DISPLAY -u WAYLAND_DISPLAY -u SWAYSOCK -u I3SOCK -u HYPRLAND_INSTANCE_SIGNATURE \
        -u WAYLAND_SOCKET -u RUNE_HEADLESS HOME="$root/home" XDG_RUNTIME_DIR="$root/runtime" \
        XDG_CONFIG_HOME="$root/config" XDG_CACHE_HOME="$root/cache" XDG_STATE_HOME="$root/state" \
        XDG_DATA_HOME="$root/data" XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=sway \
        GIO_USE_VFS=local GSETTINGS_BACKEND=memory \
        dbus-run-session -- bash "$0" --isolated "$app" "$root" "${2:-}"
    exit
fi

fixtures=$(realpath "$(dirname "$0")/window_clip.py")
app=$2
root=$3
[[ $HOME == "$root/home" && $XDG_RUNTIME_DIR == "$root/runtime" ]]
cd "$root"
printf 'default_border none\noutput * mode 1440x900\nseat seat0 fallback true\n' >sway.conf
export WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=1 WLR_RENDERER=pixman
sway --config "$root/sway.conf" >sway.log 2>&1 &
compositor=$!
keyboard_pid=
finish_display() {
    if [[ -n $keyboard_pid ]]; then
        kill "$keyboard_pid" 2>/dev/null || true
        wait "$keyboard_pid" 2>/dev/null || true
    fi
    kill "$compositor" 2>/dev/null || true
    wait "$compositor" 2>/dev/null || true
    if [[ -n $4 ]]; then
        mkdir -p "$4"
        for item in *.png app.log tree.json sway.log; do
            if [[ -f $item ]]; then cp "$item" "$4/"; fi
        done
    fi
}
trap 'finish_display "$@"' EXIT
for i in {1..80}; do
    [[ -S "$XDG_RUNTIME_DIR/sway-ipc.$UID.$compositor.sock" && -S "$XDG_RUNTIME_DIR/wayland-1" ]] && break
    if ! kill -0 "$compositor" 2>/dev/null; then cat sway.log; exit 1; fi
    sleep 0.1
done
export SWAYSOCK="$XDG_RUNTIME_DIR/sway-ipc.$UID.$compositor.sock" WAYLAND_DISPLAY=wayland-1
test -S "$SWAYSOCK" && test -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" || { cat sway.log; exit 1; }
dbus-update-activation-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
if [[ ${RUNE_TEST_TRAY:-} == 1 ]]; then
    python3 "$(dirname "$fixtures")/tray.py" "$app" "$root"
    exit
fi
# Keep the headless seat's keyboard capability present from startup. If
# the first wtype command adds the keyboard, its shortcut can precede
# the client's wl_keyboard binding and never reach the window.
wtype -k Shift_L -s 120000 &
keyboard_pid=$!
for i in {1..80}; do
    swaymsg -t get_inputs >inputs.json
    if grep -Eq '"type"[[:space:]]*:[[:space:]]*"keyboard"' inputs.json; then break; fi
    sleep 0.05
done
grep -Eq '"type"[[:space:]]*:[[:space:]]*"keyboard"' inputs.json || { cat inputs.json; exit 1; }
python3 "$fixtures" create clip.mp4
"$app" >app.log 2>&1 &
client=$!
for i in {1..80}; do
    if swaymsg -t get_tree | grep -F '"app_id": "org.stremio.Rune"' >/dev/null; then break; fi
    if ! kill -0 "$client" 2>/dev/null; then cat app.log; exit 1; fi
    sleep 0.1
done
swaymsg -t get_tree >tree.json
grep -q 'org.stremio.Rune' tree.json || { cat app.log; exit 1; }
sleep 2
grim board.png
swaymsg '[app_id="^org\.stremio\.Rune$"] focus' >/dev/null
wtype -s 400 -k Shift_L -s 200 -M ctrl -s 140 -k f -s 110 -m ctrl -s 450 -d 110 'sherlock' -s 850 -k Return -s 300
sleep 2
grim results.png
grep -q 'sherlock' data/stremio-rune/search_history.json
"$app" "file://$root/clip.mp4"
sleep 1.5
wtype -s 250 -k space -s 200
sleep 0.35
grim pause.png
sleep 0.45
grim later.png
wtype -s 250 -k Right -s 100
sleep 0.6
grim seek.png
python3 "$fixtures" verify "$root"
wtype -s 250 -k Escape -s 100
sleep 0.5
"$app" 'stremio:///settings'
sleep 0.6
grim settings.png
swaymsg '[app_id="^org\.stremio\.Rune$"] kill' >/dev/null
wait "$client"
if grep -Fq 'panicked' app.log; then cat app.log; exit 1; fi
echo "Native Wayland window, keyboard search, file handoff, transport keys, deep link and exit passed."
