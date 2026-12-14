#!/usr/bin/env bash
# Optional per-user installation from the extracted Linux package.
set -euo pipefail
cd "$(dirname -- "$0")"
bin="$HOME/.local/bin/stremio-rune"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
id=org.stremio.Rune
entry="$data/applications/$id.desktop"
runtime="$HOME/.local/lib/stremio-rune/stremio-service"
icon="$data/icons/hicolor/512x512/apps/$id.png"
if [[ $bin == *[$'\n\r%"\\$`']* || $bin != /* || $data != /* ]]; then
    echo 'Use an absolute home and data directory without desktop entry escape characters.' >&2
    exit 1
fi
for dest in "$bin" "$entry" "$icon" "$runtime/"{node,server.js,LICENSE-node.txt}; do
    if [[ -L $dest || -e $dest && ! -f $dest ]]; then
        printf 'Cannot replace %s\n' "$dest" >&2
        exit 1
    fi
done
install -d -- "$runtime" "$(dirname "$bin")" "$(dirname "$entry")" "$(dirname "$icon")"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
while IFS= read -r line; do
    if [[ $line == Exec=* ]]; then
        printf 'Exec="%s" %%U\n' "$bin"
    else
        printf '%s\n' "$line"
    fi
done < "$id.desktop" > "$work/$id.desktop"
if command -v desktop-file-validate >/dev/null; then
    desktop-file-validate "$work/$id.desktop"
fi
install -m755 -- stremio-service/node "$runtime"
install -m644 -- stremio-service/{server.js,LICENSE-node.txt} "$runtime"
install -m755 -- stremio-rune "$bin"
install -m644 -- "$id.png" "$icon"
install -m644 -- "$work/$id.desktop" "$entry"
if command -v update-desktop-database >/dev/null; then
    update-desktop-database "$data/applications"
fi
printf 'Installed %s\nLauncher %s\n' "$bin" "$entry"
