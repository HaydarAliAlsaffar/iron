#!/bin/bash
# Builds "Iron Dev" (bundle id app.iron.dev) and installs it to /Applications/Iron Dev.app.
# Its own id gives it its own data folder, WebKit store and caches, so testing never touches
# the daily Iron's tabs, sign-ins, passwords pairing or bookmarks.
set -eu
cd "$(dirname "$0")/../app"
npm run tauri build -- --config '{"identifier":"app.iron.dev","productName":"Iron Dev"}'
OUT="src-tauri/target/release/bundle/macos/Iron Dev.app"
osascript -e 'tell application id "app.iron.dev" to quit' 2>/dev/null || true
ditto "$OUT" "/Applications/Iron Dev.app"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -u "$OUT" || true
rm -rf "$OUT"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "/Applications/Iron Dev.app"
echo "Installed /Applications/Iron Dev.app"
