#!/bin/bash
# Build Iron and replace /Applications/Iron.app in place. Waits for Iron to quit (up to 2 h),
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
for _ in $(seq 1 1440); do pgrep -x iron >/dev/null || break; sleep 5; done
if pgrep -x iron >/dev/null; then echo "Iron is still open after 2 h, not installing" >&2; exit 1; fi
ditto "$OUT" /Applications/Iron.app
"$LSREG" -u "$OUT" || true
rm -rf "$OUT"
"$LSREG" -f /Applications/Iron.app
echo "Installed /Applications/Iron.app"
