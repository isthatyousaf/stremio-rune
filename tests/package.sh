#!/usr/bin/env bash
# Smoke-test a packaged build and its installer in an isolated home.
set -euo pipefail
cd "$(dirname "$0")/.."
archive=$(realpath "${1:?Usage: tests/package.sh target/dist/ARCHIVE.tar.gz}")
name=$(basename "$archive" .tar.gz)
repo="$PWD"
python=${PYTHON:-python3}
server_hash=$(sed -n 's/^const CHECKSUM: .*"\([0-9a-f]*\)";$/\1/p' src/engine/server.rs)
runtime_hash=$(sed -n 's/^const NODE_CHECKSUM: .*"\([0-9a-f]*\)";$/\1/p' src/engine/server.rs)
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
(cd "$(dirname "$archive")" && sha256sum -c "$name.tar.gz.sha256")
tar -xzf "$archive" -C "$tmp"
cd "$tmp/$name"
for file in "$repo"/{README.md,REFERENCE.md,LICENSE.md,assets/images/stremio_symbol.png,docs/images/*}; do
    cmp "$file" "${file#"$repo/"}"
done
cmp "$repo/licenses/Stremio-Web.txt" licenses/Stremio-Web.txt
test -s licenses/dependencies.txt
test -s stremio-service/LICENSE-node.txt
printf '%s  %s\n' "$server_hash" stremio-service/server.js "$runtime_hash" stremio-service/node | sha256sum -c
test "$(stremio-service/node --version)" == v24.24.0
test ! -e profile.json
desktop-file-validate org.stremio.Rune.desktop
readelf -d stremio-rune | grep 'libmpv.so'
export HOME="$tmp/test user"
export XDG_DATA_HOME="$HOME/app data"
export XDG_CACHE_HOME="$HOME/cache"
export XDG_CONFIG_HOME="$HOME/config"
mkdir -p "$HOME"
./install.sh
bin="$HOME/.local/bin/stremio-rune"
cmp "$bin" stremio-rune
for part in node server.js LICENSE-node.txt; do
    cmp "stremio-service/$part" "$HOME/.local/lib/stremio-rune/stremio-service/$part"
done
entry="$XDG_DATA_HOME/applications/org.stremio.Rune.desktop"
desktop-file-validate "$entry"
grep -Fqx "Exec=\"$bin\" %U" "$entry"
cmp org.stremio.Rune.png "$XDG_DATA_HOME/icons/hicolor/512x512/apps/org.stremio.Rune.png"
test ! -e "$XDG_CONFIG_HOME/mimeapps.list"
printf '%s' '[{"t":0.2,"open_url":"stremio:///settings/player"}]' > "$tmp/launch.json"
timeout 45 "$bin" --realtime --scale 1 --size 1280x720 --script "$tmp/launch.json" --at 1.4 \
    --snap "$tmp/launch.png" --tree "$tmp/launch.tree"
test -s "$tmp/launch.png"
grep -q 'sub-language' "$tmp/launch.tree"
test ! -e "$XDG_DATA_HOME/stremio-rune/profile.json"
# The installed app must start the bundled service even without Node in PATH.
mkdir -p "$tmp/no-node"
ln -s "$(command -v ffmpeg)" "$tmp/no-node/ffmpeg"
ln -s "$(command -v ffprobe)" "$tmp/no-node/ffprobe"
ln -s "$(command -v ps)" "$tmp/no-node/ps"
PYTHONDONTWRITEBYTECODE=1 unshare --user --map-root-user --net -- bash -c '
    ip link set lo up && PATH="$1" "$2" "$3/tests/service.py" "$4"
' _ "$tmp/no-node" "$(command -v "$python")" "$repo" "$bin"
echo 'Archive, launcher, icon, guest startup and bundled service passed.'
