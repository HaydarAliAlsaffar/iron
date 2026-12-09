#!/bin/bash
# Build Iron and replace /Applications/Iron.app in place. Waits until Iron is quit (no time limit),
# never kills it. The built copy is unregistered and deleted, so macOS knows only
# /Applications/Iron.app and /Applications/Iron Dev.app.
set -eu
cd "$(dirname "$0")/../app"
LSREG=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
OUT="src-tauri/target/release/bundle/macos/Iron.app"
npm run tauri build
# Test-only code must not be in the daily build.
if nm src-tauri/target/release/iron | grep -q -e TEST_ANSWER -e SLEEP_MIN_ID -e IRON_SYNC_CONTROL -e GESTURE_FOR_TESTS; then
  echo "test code found in the release binary, not installing" >&2
  exit 1
fi
# Never quit Iron for the user (Ali 09/12/26): wait however long it stays open.
while pgrep -x iron >/dev/null; do sleep 5; done
ditto "$OUT" /Applications/Iron.app
"$LSREG" -u "$OUT" || true
rm -rf "$OUT"
"$LSREG" -f /Applications/Iron.app
echo "Installed /Applications/Iron.app"
