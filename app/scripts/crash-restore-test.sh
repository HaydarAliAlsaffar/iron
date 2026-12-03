#!/bin/bash
# Crash restore test. Builds nothing: run `npm run tauri build -- --features selftest` first.
# Runs the selftest binary hidden (no window, no focus) with a temp data folder:
#   1. clean start with a saved session: tabs come back on their own, only the active tab
#      has a webview (lazy restore). Then it adds a tab, waits for the save, and is killed with -9.
#   2. start again: running.flag is left over, so "Restore tabs" is offered (4 tabs). Work
#      a little (the current session keeps saving), then kill -9 again.
#   3. start again: the old and the newer tabs are both offered (5, one address was in both), session.json is not
#      lost, restoring brings all 6 back and removes the recovery file. Clean exit.
#   4. start again: clean start, the 5 tabs come back on their own.
# Usage: scripts/crash-restore-test.sh [path-to-iron-binary]
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
BIN="${1:-$HERE/../src-tauri/target/release/bundle/macos/Iron.app/Contents/MacOS/iron}"
[ -x "$BIN" ] || { echo "FAIL no binary at $BIN (build with --features selftest first)"; exit 1; }
WORK="$(mktemp -d)"
DATA="$WORK/data"
PID=""
cleanup() { [ -n "$PID" ] && kill -9 "$PID" 2>/dev/null; rm -rf "$WORK"; }
trap cleanup EXIT
fails=0
check() { # name, file, pattern
  if grep -Eq "$3" "$2"; then echo "PASS $1"; else echo "FAIL $1 (wanted /$3/)"; sed 's/^/    /' "$2"; fails=$((fails + 1)); fi
}
wait_for() { # file, pattern, seconds
  for _ in $(seq 1 $(($3 * 5))); do grep -Eq "$2" "$1" 2>/dev/null && return 0; sleep 0.2; done
  return 1
}
# Tabs point at a closed local port, so nothing touches the network.
mkdir -m 700 "$DATA"
: > "$DATA/.iron-selftest-root" # the test build only starts on a new, empty or marked folder
printf '{"tabs":["http://127.0.0.1:1/a","http://127.0.0.1:1/b","http://127.0.0.1:1/c"],"active":1,"closed":[]}' > "$DATA/session.json"

echo "== run 1: clean start, then kill -9"
"$BIN" --crash-probe --probe-edit --data-dir "$DATA" > "$WORK/run1.txt" 2> "$WORK/run1.err" &
PID=$!
wait_for "$WORK/run1.txt" "PROBE ready" 30 || echo "FAIL run 1 never became ready"
kill -9 "$PID"; wait "$PID" 2>/dev/null; PID=""
check "run 1 restored 3 tabs on its own, 1 webview (lazy), active tab 1" "$WORK/run1.txt" "PROBE start offer=0 tabs=3 active=1 webviews=1"
check "run 1 saved the new tab before the kill" "$WORK/run1.txt" "PROBE ready saved=true file_tabs=4"
[ -e "$DATA/running.flag" ] && echo "PASS running.flag left behind by the kill" || { echo "FAIL running.flag missing after kill"; fails=$((fails + 1)); }

echo "== run 2: after the crash, work a little, crash again"
"$BIN" --crash-probe --probe-edit --data-dir "$DATA" > "$WORK/run2a.txt" 2> "$WORK/run2a.err" &
PID=$!
wait_for "$WORK/run2a.txt" "PROBE ready" 30 || echo "FAIL run 2 never became ready"
kill -9 "$PID"; wait "$PID" 2>/dev/null; PID=""
check "run 2 offers Restore tabs (4) and opens a fresh tab" "$WORK/run2a.txt" "PROBE start offer=4 tabs=1 active=0 webviews=1"
check "run 2 kept saving the current session (home + extra tab) while the offer was open" "$WORK/run2a.txt" "PROBE ready saved=true file_tabs=2"
[ -e "$DATA/session.recovery.json" ] && echo "PASS recovery file holds the crashed session" || { echo "FAIL recovery file missing"; fails=$((fails + 1)); }

echo "== run 3: second crash: both sessions are offered, then restore"
"$BIN" --crash-probe --probe-restore --data-dir "$DATA" > "$WORK/run3.txt" 2> "$WORK/run3.err" &
PID=$!
wait_for "$WORK/run3.txt" "PROBE resolved" 30 || echo "FAIL run 3 never restored"
for _ in $(seq 1 50); do kill -0 "$PID" 2>/dev/null || break; sleep 0.2; done
if kill -0 "$PID" 2>/dev/null; then echo "FAIL run 3 did not exit by itself"; fails=$((fails + 1)); kill -9 "$PID"; fi
wait "$PID" 2>/dev/null; PID=""
check "run 3 offers the old 4 tabs plus the newer ones, each address once (5)" "$WORK/run3.txt" "PROBE start offer=5 tabs=1 active=0 webviews=1"
check "run 3 saved the current session and kept the recovery file while the offer was open" "$WORK/run3.txt" "PROBE offer_open recovery_file=true session_file_tabs=1"
check "run 3 restore brought back 5 tabs, 1 webview, newest active" "$WORK/run3.txt" "PROBE restored offer=0 tabs=5 active=3 webviews=1"
check "run 3 removed the recovery file after Restore" "$WORK/run3.txt" "PROBE resolved recovery_file=false"
[ -e "$DATA/running.flag" ] && { echo "FAIL running.flag still there after a clean exit"; fails=$((fails + 1)); } || echo "PASS running.flag removed on clean exit"

echo "== run 4: after a clean quit"
"$BIN" --crash-probe --data-dir "$DATA" > "$WORK/run4.txt" 2> "$WORK/run4.err" &
PID=$!
wait_for "$WORK/run4.txt" "PROBE start" 30 || echo "FAIL run 4 never started"
for _ in $(seq 1 50); do kill -0 "$PID" 2>/dev/null || break; sleep 0.2; done
kill -9 "$PID" 2>/dev/null; wait "$PID" 2>/dev/null; PID=""
check "run 4 restored 5 tabs on its own, no bar" "$WORK/run4.txt" "PROBE start offer=0 tabs=5 active=3 webviews=1"

echo "== single instance: a second app on the same folder must exit and touch nothing"
"$BIN" --crash-probe --probe-edit --data-dir "$DATA" > "$WORK/one.txt" 2> "$WORK/one.err" &
PID=$!
wait_for "$WORK/one.txt" "PROBE ready" 30 || echo "FAIL first instance never became ready"
before="$(cat "$DATA/session.json")"
"$BIN" --crash-probe --data-dir "$DATA" > "$WORK/two.txt" 2> "$WORK/two.err" &
SECOND=$!
for _ in $(seq 1 50); do kill -0 "$SECOND" 2>/dev/null || break; sleep 0.2; done
if kill -0 "$SECOND" 2>/dev/null; then echo "FAIL second instance is still running"; fails=$((fails + 1)); kill -9 "$SECOND"; else echo "PASS second instance exited"; fi
check "second instance said why" "$WORK/two.err" "already running"
[ ! -s "$WORK/two.txt" ] && echo "PASS second instance printed no state" || { echo "FAIL second instance printed state"; fails=$((fails + 1)); }
[ "$before" = "$(cat "$DATA/session.json")" ] && echo "PASS session file untouched by the second instance" || { echo "FAIL session file changed"; fails=$((fails + 1)); }
kill -9 "$PID"; wait "$PID" 2>/dev/null; PID=""

[ "$fails" -eq 0 ] && echo "ALL PASS" || { echo "SOME FAILED ($fails)"; exit 1; }
