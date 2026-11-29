#!/bin/bash
# Regenerates src-tauri/resources/ubo-1.77.0-scriptlets.json (the uBlock Origin scriptlets the
# engine can inject). Not run by the build: the output file is committed.
# Usage: scripts/gen-scriptlets.sh <ubo-src folder>
# The folder is uBO's src/js at the pinned commit 07960e23ab0a994b4ffb88be35d625cd8aa6ad7b
# (release 1.77.0), with the files listed in spikes/02-youtube/gen/src/main.rs (UBO_FILES).
# The converter runs under `node --permission`: read-only access, no network, no spawn.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
SRC="$(cd "$1" && pwd)"
node --permission --allow-fs-read="$SRC" --allow-fs-read="$HERE/convert-scriptlets.mjs" \
  "$HERE/convert-scriptlets.mjs" "$SRC" > "$HERE/../src-tauri/resources/ubo-1.77.0-scriptlets.json.new"
mv "$HERE/../src-tauri/resources/ubo-1.77.0-scriptlets.json.new" "$HERE/../src-tauri/resources/ubo-1.77.0-scriptlets.json"
