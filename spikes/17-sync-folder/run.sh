#!/bin/bash
# Spike 17: a plain iCloud Drive folder as Iron's sync transport. docs/SYNC-SPEC.md section 11,
# results in docs/SPIKES.md section 17.
#   ./run.sh measure   items 1 to 5 on this Mac (about 5 min, mostly waiting for uploads).
# The probe runs inside an ad hoc signed .app started with `open`, so macOS asks about (and
# remembers) this app, not the terminal. Everything it makes goes into one throwaway folder
# "Iron Spike 17 <hex>" in iCloud Drive and one in Application Support; both are removed at the end.
set -uo pipefail
cd "$(dirname "$0")"
CLOUD="$HOME/Library/Mobile Documents/com~apple~CloudDocs"
TAG=$(openssl rand -hex 4)
DIR="$CLOUD/Iron Spike 17 $TAG"
STAGE="$HOME/Library/Application Support/app.iron.spike17/out"
APP=build/Spike17.app
OUT=$(mktemp -d /tmp/spike17.XXXXXX)

bundle() {  # $1: a marker baked into the binary, so a "rebuild" has a new code hash
  SPIKE17_MARK="$1" cargo build --release --offline -q || exit 1
  rm -rf "$APP"; mkdir -p "$APP/Contents/MacOS"
  cp target/release/spike17 "$APP/Contents/MacOS/spike17"
  cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>app.iron.spike17</string>
<key>CFBundleName</key><string>Spike17</string>
<key>CFBundleExecutable</key><string>spike17</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>
EOF
  codesign -s - --force "$APP" 2>/dev/null || { echo "codesign failed"; exit 1; }
  echo "bundle mark=$1 cdhash=$(codesign -dvvv "$APP" 2>&1 | sed -n 's/^CDHash=//p')"
}

run() {  # run the app with args, wait up to $TIMEOUT s, print its output
  local name=$1; shift
  : > "$OUT/$name.out"
  open -n -g -j -W --stdout "$OUT/$name.out" --stderr "$OUT/$name.err" "$APP" --args "$@" &
  local opener=$! waited=0
  while kill -0 "$opener" 2>/dev/null && [ "$waited" -lt "${TIMEOUT:-30}" ]; do sleep 1; waited=$((waited+1)); done
  if kill -0 "$opener" 2>/dev/null; then
    echo "$name: no answer after ${TIMEOUT:-30} s (a prompt, or a hang)"
    screencapture -x "$OUT/$name-screen.png" 2>/dev/null && echo "$name: screen saved to $OUT/$name-screen.png"
    pkill -f "$APP/Contents/MacOS/spike17" ; kill "$opener" 2>/dev/null
  fi
  wait "$opener" 2>/dev/null
  sed "s/^/$name: /" "$OUT/$name.out"
}

case "${1:-}" in
  measure)
    echo "macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion)), folder tag $TAG"
    bundle one
    run tcc1 tcc "$DIR"
    run coord coord "$STAGE" "$DIR"
    bundle two
    run tcc2 tcc "$DIR"
    # Item 3: evict the coordinated file, then read it back (coordinator, then plain read on a second copy).
    F=$(ls "$DIR" | grep '^coord-' | head -1)
    cp "$DIR/$F" "$DIR/plain-$F"
    sleep 20
    for f in "$F" "plain-$F"; do echo "evict $f: $(brctl evict "$DIR/$f" 2>&1 | tr '\n' ' ')"; done
    sleep 5
    echo "names after evict: $(ls -A "$DIR" | tr '\n' ' ')"
    run flags flags "$DIR/$F"
    run read read "$DIR/$F"
    run plainread plainread "$DIR/plain-$F"
    # Item 4: 5,000 files, listing time, then upload progress (the closest this Mac can get to a second one).
    TIMEOUT=300 run make make "$DIR/many" 5000
    run list list "$DIR/many"
    for i in $(seq 1 18); do sleep 10; r=$(TIMEOUT=60 run up uploaded "$DIR/many"); echo "t=$((i*10))s $r"; case "$r" in *" no=0 unknown=0"*) break;; esac; done
    # Item 5: identity facts of a SQLite file: same across launches and rebuilds; after cp, cp -p, ditto.
    I="$OUT/ident"; mkdir -p "$I"; sqlite3 "$I/browser.db" 'CREATE TABLE t(x); INSERT INTO t VALUES (1);'
    run id1 ident "$I/browser.db"
    bundle three
    run id2 ident "$I/browser.db"
    cp "$I/browser.db" "$I/cp.db"; cp -p "$I/browser.db" "$I/cpp.db"; ditto "$I/browser.db" "$I/ditto.db"; cp -c "$I/browser.db" "$I/clone.db"
    for f in cp cpp ditto clone; do run "id-$f" ident "$I/$f.db"; done
    # Same path, replaced by a copy of itself (a restore puts a new file at the old path).
    cp "$I/browser.db" "$I/r.db" && mv "$I/r.db" "$I/browser.db" && run id-restored ident "$I/browser.db"
    # Item 6 stand-in (no second Mac): a file another device "wrote", placed by the shell, read by the app.
    printf '{"format":1}' > "$DIR/other.0.0123abcd.json"; run other read "$DIR/other.0.0123abcd.json"
    echo "cleanup: removing $DIR and $STAGE and $OUT/ident"
    rm -rf "$DIR" "$HOME/Library/Application Support/app.iron.spike17" "$I"
    echo "output kept in $OUT"
    ;;
  again)
    # Items 1 (no root listing), 2 and 3, with a new build.
    echo "macOS $(sw_vers -productVersion), folder tag $TAG"
    bundle four
    run sub sub "$DIR"
    run coord coord "$STAGE" "$DIR"
    F=$(ls "$DIR" | grep '^coord-' | head -1)
    cp "$DIR/$F" "$DIR/plain-$F"
    for i in $(seq 1 12); do sleep 5; r=$(run up uploaded "$DIR"); case "$r" in *" no=0 unknown=0"*) break;; esac; done; echo "$r"
    for f in "$F" "plain-$F"; do echo "evict $f: $(brctl evict "$DIR/$f" 2>&1 | head -c 300 | tr '\n' ' ')"; done
    sleep 5
    echo "names after evict: $(ls -A "$DIR" | tr '\n' ' ')"
    run flags flags "$DIR/$F"
    run read read "$DIR/$F"
    run plainread plainread "$DIR/plain-$F"
    run read2 read "$DIR/$F"
    echo "cleanup: removing $DIR and the spike's Application Support folder"
    rm -rf "$DIR" "$HOME/Library/Application Support/app.iron.spike17"
    echo "output kept in $OUT"
    ;;
  *) echo "usage: ./run.sh measure | again"; exit 2 ;;
esac
