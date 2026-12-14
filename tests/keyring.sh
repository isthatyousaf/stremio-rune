#!/usr/bin/env bash
# Run the actual desktop storage backend on a private bus and a disposable keyring.
set -euo pipefail
binary=$(cargo test --locked --bin stremio-rune --no-run --message-format=json |
    python3 -c 'import json,sys
for row in sys.stdin:
    obj=json.loads(row)
    if obj.get("executable") and obj["target"]["name"]=="stremio-rune":
        print(obj["executable"])')
test -x "$binary"
root=$(mktemp -d)
cleanup() {
    if [[ -n ${secrets:-} ]]; then kill "$secrets" 2>/dev/null || true; fi
    if [[ -n ${bus:-} ]]; then kill "$bus" 2>/dev/null || true; fi
    wait || true
    rm -rf -- "$root"
}
trap cleanup EXIT
mkdir -m700 "$root"/{runtime,home,control,cache,config,data}
unset GNOME_KEYRING_CONTROL DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET RUNE_CREDENTIALS RUNE_HEADLESS
export HOME="$root/home" XDG_CONFIG_HOME="$root/config" XDG_RUNTIME_DIR="$root/runtime"
export XDG_CACHE_HOME="$root/cache" XDG_DATA_HOME="$root/data" RUNE_TEST_BUS_ROOT="$root"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$root/bus"
dbus-daemon --session --nofork --address="$DBUS_SESSION_BUS_ADDRESS" &
bus=$!
for i in {1..40}; do [[ -S $root/bus ]] && break; sleep 0.05; done
test -S "$root/bus"
gnome-keyring-daemon --foreground --unlock --components=secrets --control-directory="$root/control" <<<"temporary fixture" &
secrets=$!
for i in {1..80}; do
    pid=$(busctl --address="$DBUS_SESSION_BUS_ADDRESS" --no-pager --no-legend list |
        awk '$1 == "org.freedesktop.secrets" {print $2}')
    [[ $pid == "$secrets" ]] && break
    sleep 0.05
done
test "$pid" = "$secrets"
for stage in pending already-accepted after-save pending restore-draft after-save \
    pending-read restore-draft after-save pending-all restore-draft after-save \
    library-offline library-retry position-save position-recover pending-shared restore-admin pending-managed restore-admin; do
    echo "Checking $stage"
    RUNE_TEST_PHASE=$stage timeout 25s "$binary" --ignored --exact engine::auth_test::collection::restart_with_a_pending_upload
done
for stage in save restore guest save offline recover guest; do
    echo "Checking $stage"
    address="unix:path=$root/bus"
    if [[ $stage == offline ]]; then address="unix:path=$root/offline-bus"; fi
    DBUS_SESSION_BUS_ADDRESS="$address" RUNE_TEST_PHASE=$stage timeout 20s "$binary" --ignored --exact engine::storage::tests::private_secret_service
done
