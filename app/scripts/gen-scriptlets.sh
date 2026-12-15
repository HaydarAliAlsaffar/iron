#!/bin/bash
# Regenerates src-tauri/resources/ubo-scriptlets.json (the uBlock Origin scriptlets the
# engine can inject). Not run by the build: the output file is committed.
# Usage: scripts/gen-scriptlets.sh <ubo-src folder>
# The folder is uBO's src/js at the pinned commit 7985217429bf342630c118c41bd30d40f79b67e9
# (master, 14/12/26: 1.77.4 plus the trusted-prevent-dom-bypass fixes of 12-13/12/26), with the files listed in spikes/02-youtube/gen/src/main.rs (UBO_FILES).
# The converter runs under `node --permission`: read-only access, no network, no spawn.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
SRC="$(cd "$1" && pwd)"
node --permission --allow-fs-read="$SRC" --allow-fs-read="$HERE/convert-scriptlets.mjs" \
  "$HERE/convert-scriptlets.mjs" "$SRC" > "$HERE/../src-tauri/resources/ubo-scriptlets.json.new"
mv "$HERE/../src-tauri/resources/ubo-scriptlets.json.new" "$HERE/../src-tauri/resources/ubo-scriptlets.json"
